import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import type { SettingsSection } from './SettingsView';

const LABELS = {
  agents: 'tasks.action.openAgentSettings',
  projects: 'tasks.action.openProjectSettings',
} as const satisfies Partial<Record<SettingsSection, MessageKey>>;

/** The settings sections a failure or an interruption can point to. */
export type NoticeSettings = keyof typeof LABELS;
export type OpenSettings = (section: NoticeSettings) => void;

/** Only opens the settings: nothing is resumed or retried. */
export function OpenSettingsButton({ section, disabled, onOpen }: { section: NoticeSettings; disabled?: boolean; onOpen: OpenSettings }) {
  const tr = useT();
  return <button type="button" className="secondary-button" disabled={disabled} onClick={() => onOpen(section)}>{tr(LABELS[section])}</button>;
}
