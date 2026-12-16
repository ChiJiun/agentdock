import { useRef, useState, type ReactElement } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { UPDATE_ERROR_CODES, updateInstall, type UpdateErrorCode } from '../ipc/update';

const isCode = (v: unknown): v is UpdateErrorCode => (UPDATE_ERROR_CODES as readonly unknown[]).includes(v);
const KNOWN_ELSEWHERE = ['starting', 'startup_failed', 'internal'] as const;

/** Message key of an update IPC rejection; unknown codes read as `internal`. */
export function updateErrorKey(error: unknown): MessageKey {
  const code = (error as { code?: unknown } | null)?.code;
  const known = isCode(code) || (KNOWN_ELSEWHERE as readonly unknown[]).includes(code);
  return `update.error.${known ? String(code) : 'internal'}` as MessageKey;
}

/**
 * Asks before `update_install(tag)`, which downloads, verifies, closes AgentDock and runs the
 * installer. While it runs the confirm button is disabled; `update_install` resolves only when
 * AgentDock did not exit, which is shown as a launch failure.
 */
export function UpdateInstallDialog({ tag, version, onClose }: { tag: string; version: string; onClose: () => void }): ReactElement {
  const tr = useT();
  const [busy, setBusy] = useState(false);
  const sent = useRef(false);
  const [error, setError] = useState<MessageKey | null>(null);
  async function confirm() {
    if (sent.current) return;
    sent.current = true;
    setBusy(true);
    setError(null);
    try {
      await updateInstall(tag);
      setError('update.error.update_launch_failed');
    } catch (e) {
      setError(updateErrorKey(e));
    }
    sent.current = false;
    setBusy(false);
  }
  return <div className="settings-overlay update-dialog-overlay" role="dialog" aria-modal="true" aria-labelledby="update-dialog-title" data-update-dialog>
    <div className="update-dialog">
      <h3 id="update-dialog-title">{tr('update.confirm.title')}</h3>
      <p>{tr('update.confirm.body', { version })}</p>
      {busy && <p role="status">{tr('update.installing')}</p>}
      {error !== null && <p role="alert" className="update-error">{tr(error)}</p>}
      <div className="update-dialog-actions">
        <button type="button" disabled={busy} onClick={onClose}>{tr('update.confirm.cancel')}</button>
        <button type="button" className="primary-button" disabled={busy} data-update-confirm onClick={() => { void confirm(); }}>{tr('update.confirm.ok')}</button>
      </div>
    </div>
  </div>;
}
