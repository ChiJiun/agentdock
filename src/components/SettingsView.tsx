import { useCallback, useEffect, useRef, useState, type KeyboardEvent as ReactKeyboardEvent, type ReactElement } from 'react';
import { X } from 'lucide-react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { AdapterSettings } from './AdapterSettings';
import { CheckSettings, DiscardChecksDialog, type CheckSettingsState } from './CheckSettings';
import { DogfoodPanel } from './DogfoodPanel';
import { PolicySettings } from './PolicySettings';
import { ProjectsSettings } from './ProjectsSettings';
import { UpdateSettings } from './UpdateSettings';
import { useUpdateInstalling } from '../hooks/useUpdateInstalling';

/** UI-only section ids; later packets append theirs (P6-4 'checks', P8-5a 'projects', P9-2a 'dogfood'). */
export const SETTINGS_SECTIONS = ['agents', 'checks', 'projects', 'approvals', 'updates', 'dogfood'] as const;
export type SettingsSection = typeof SETTINGS_SECTIONS[number];

const LABELS: Record<SettingsSection, MessageKey> = { agents: 'settings.section.agents', checks: 'settings.section.checks', projects: 'settings.section.projects', approvals: 'settings.section.approvals', updates: 'settings.section.updates', dogfood: 'settings.section.dogfood' };

const isSection = (v: string | undefined): v is SettingsSection => (SETTINGS_SECTIONS as readonly (string | undefined)[]).includes(v);

/** Overlay page opened by the sidebar "Settings" button; `onClose` returns to the workspace. */
export function SettingsView({ initialSection, initialProjectId, onClose, onProjectsChanged }: { initialSection?: string; initialProjectId?: string; onClose: () => void; onProjectsChanged?: () => void }): ReactElement {
  const tr = useT();
  const [section, setSection] = useState<SettingsSection>(isSection(initialSection) ? initialSection : 'agents');
  const heading = useRef<HTMLHeadingElement>(null);
  // While an update is being downloaded the page must stay: its confirm dialog is inside it.
  const installing = useUpdateInstalling();
  useEffect(() => heading.current?.focus(), []);
  // Unsaved checks are asked about before the section or the page goes away; a running save holds both.
  const [checks, setChecks] = useState<CheckSettingsState>('clean');
  const [leaving, setLeaving] = useState<() => void>();
  const saving = checks === 'saving';
  const leave = useCallback((go: () => void) => {
    if (checks === 'saving') return;
    if (checks === 'dirty') setLeaving(() => go); else go();
  }, [checks]);
  useEffect(() => {
    const escape = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.isComposing || event.keyCode === 229) return;
      event.preventDefault();
      leave(onClose);
    };
    window.addEventListener('keydown', escape);
    return () => window.removeEventListener('keydown', escape);
  }, [leave, onClose]);
  /**
   * Tab cycling, so the page behind the overlay is not reachable. Focus can sit on a `tabIndex={-1}` element in
   * front of the first or behind the last control (a heading, a status note); the browser would leave from there.
   */
  function trapFocus(event: ReactKeyboardEvent<HTMLDivElement>) {
    if (event.key !== 'Tab') return;
    const dialog = event.currentTarget;
    const focusable = [...dialog.querySelectorAll<HTMLElement>('button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])')]
      // A disabled fieldset disables its fields without giving them the attribute.
      .filter(el => !el.matches(':disabled'));
    if (!focusable.length) { event.preventDefault(); return; }
    const first = focusable[0]!;
    const last = focusable[focusable.length - 1]!;
    const active = document.activeElement;
    const outside = !active || !dialog.contains(active);
    const beyond = (edge: HTMLElement, side: number) => active !== null && (edge.compareDocumentPosition(active) & side) !== 0;
    if (event.shiftKey && (outside || active === first || beyond(first, Node.DOCUMENT_POSITION_PRECEDING))) {
      event.preventDefault(); last.focus();
    } else if (!event.shiftKey && (outside || active === last || beyond(last, Node.DOCUMENT_POSITION_FOLLOWING))) {
      event.preventDefault(); first.focus();
    }
  }
  return <div className="settings-overlay" role="dialog" aria-modal="true" aria-labelledby="settings-title" data-settings-view onKeyDown={trapFocus}>
    <div className="settings-page">
      <header className="settings-header">
        <h2 id="settings-title" tabIndex={-1} ref={heading}>{tr('settings.title')}</h2>
        <button type="button" className="icon-button" data-settings-close disabled={installing || saving} aria-label={tr('settings.close')} title={tr('settings.close')} onClick={() => leave(onClose)}><X size={17}/></button>
      </header>
      <div className="settings-body">
        <nav className="settings-nav" aria-label={tr('settings.sections')}>
          {SETTINGS_SECTIONS.map(id => <button key={id} type="button" disabled={installing || saving} aria-current={section === id ? 'page' : undefined} onClick={() => { if (id !== section) leave(() => setSection(id)); }}>{tr(LABELS[id])}</button>)}
        </nav>
        <div className="settings-section" aria-labelledby="settings-section-title">
          <h3 id="settings-section-title">{tr(LABELS[section])}</h3>
          {section === 'agents' && <AdapterSettings/>}
          {section === 'checks' && <CheckSettings initialProjectId={initialProjectId} onStateChange={setChecks}/>}
          {section === 'projects' && <ProjectsSettings onChanged={onProjectsChanged}/>}
          {section === 'approvals' && <PolicySettings/>}
          {section === 'updates' && <UpdateSettings/>}
          {section === 'dogfood' && <DogfoodPanel/>}
        </div>
      </div>
    </div>
    {leaving && <DiscardChecksDialog onStay={() => setLeaving(undefined)} onDiscard={() => { setLeaving(undefined); leaving(); }}/>}
  </div>;
}
