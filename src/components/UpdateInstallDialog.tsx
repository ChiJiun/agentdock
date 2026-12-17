import { useEffect, useRef, useState, type KeyboardEvent as ReactKeyboardEvent, type ReactElement } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { UPDATE_ERROR_CODES, updateInstall, type UpdateErrorCode } from '../ipc/update';
import { beginUpdateInstall, registerUpdateDialog } from '../hooks/useUpdateInstalling';

const isCode = (v: unknown): v is UpdateErrorCode => (UPDATE_ERROR_CODES as readonly unknown[]).includes(v);
const KNOWN_ELSEWHERE = ['starting', 'startup_failed', 'internal'] as const;

/** Message key of an update IPC rejection; unknown codes read as `internal`. */
export function updateErrorKey(error: unknown): MessageKey {
  const code = (error as { code?: unknown } | null)?.code;
  const known = isCode(code) || (KNOWN_ELSEWHERE as readonly unknown[]).includes(code);
  return `update.error.${known ? String(code) : 'internal'}` as MessageKey;
}

/** Everything outside `dialog` (siblings of it and of each ancestor) cannot be reached while it is open. */
function makeOutsideInert(dialog: HTMLElement): () => void {
  const changed: Array<[HTMLElement, boolean]> = [];
  for (let node: HTMLElement | null = dialog; node?.parentElement; node = node.parentElement) {
    for (const sibling of [...node.parentElement.children] as HTMLElement[]) {
      if (sibling === node) continue;
      changed.push([sibling, sibling.inert]);
      sibling.inert = true;
    }
  }
  return () => changed.forEach(([element, previous]) => { element.inert = previous; });
}

/**
 * Asks before `update_install(tag)`, which downloads, verifies, closes AgentDock and runs the
 * installer. `tag` and `version` are the caller's snapshot from the moment the dialog opened, so
 * a later check result cannot unmount or change it. Focus starts on Cancel (never on the
 * destructive button), Tab stays inside, the rest of the page is inert, and Escape closes only
 * this dialog and only while nothing is being sent. While the request runs the dialog cannot be
 * closed, and `update_install` resolving means AgentDock did not exit, which is a launch failure.
 */
export function UpdateInstallDialog({ tag, version, onClose, onSend }: { tag: string; version: string; onClose: () => void; onSend?: () => void }): ReactElement {
  const tr = useT();
  const [busy, setBusy] = useState(false);
  const sent = useRef(false);
  const release = useRef<(() => void) | null>(null);
  const alert = useRef<HTMLParagraphElement>(null);
  const [error, setError] = useState<MessageKey | null>(null);
  const dialog = useRef<HTMLDivElement>(null);
  const cancel = useRef<HTMLButtonElement>(null);
  const busyRef = useRef(false);
  const close = useRef(onClose);
  close.current = onClose;
  busyRef.current = busy;

  useEffect(() => {
    const opener = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    cancel.current?.focus();
    const restore = dialog.current ? makeOutsideInert(dialog.current) : () => undefined;
    const unregister = registerUpdateDialog();
    // Capture phase on window: runs before the Settings page's own Escape handler, so Escape
    // never closes the page behind the dialog.
    const escape = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.isComposing || event.keyCode === 229) return;
      event.preventDefault();
      event.stopImmediatePropagation();
      if (!busyRef.current) close.current();
    };
    window.addEventListener('keydown', escape, true);
    return () => {
      window.removeEventListener('keydown', escape, true);
      restore();
      unregister();
      release.current?.();
      release.current = null;
      if (opener?.isConnected) opener.focus();
    };
  }, []);

  async function confirm() {
    if (sent.current) return;
    sent.current = true;
    onSend?.();
    setBusy(true);
    release.current = beginUpdateInstall();
    setError(null);
    try {
      await updateInstall(tag);
      setError('update.error.update_launch_failed');
    } catch (e) {
      setError(updateErrorKey(e));
    }
    sent.current = false;
    release.current?.();
    release.current = null;
    setBusy(false);
  }

  // The buttons were disabled while sending, so focus fell to <body>: land on the failure text.
  useEffect(() => { if (error !== null) alert.current?.focus(); }, [error]);

  function trapFocus(event: ReactKeyboardEvent<HTMLDivElement>) {
    if (event.key !== 'Tab') return;
    const focusable = [...event.currentTarget.querySelectorAll<HTMLElement>('button:not([disabled])')];
    if (!focusable.length) { event.preventDefault(); return; }
    const first = focusable[0]!;
    const last = focusable[focusable.length - 1]!;
    const inside = event.currentTarget.contains(document.activeElement);
    if (event.shiftKey && (document.activeElement === first || !inside)) { event.preventDefault(); last.focus(); }
    else if (!event.shiftKey && (document.activeElement === last || !inside)) { event.preventDefault(); first.focus(); }
  }

  return <div ref={dialog} className="settings-overlay update-dialog-overlay" role="dialog" aria-modal="true" aria-labelledby="update-dialog-title" data-update-dialog onKeyDown={trapFocus}>
    <div className="update-dialog">
      <h3 id="update-dialog-title">{tr('update.confirm.title')}</h3>
      <p>{tr('update.confirm.body', { version })}</p>
      {busy && <p role="status">{tr('update.installing')}</p>}
      {error !== null && <p role="alert" tabIndex={-1} ref={alert} className="update-error">{tr(error)}</p>}
      <div className="update-dialog-actions">
        <button type="button" className="secondary-button" ref={cancel} disabled={busy} onClick={onClose}>{tr('update.confirm.cancel')}</button>
        <button type="button" className="primary-button" disabled={busy} data-update-confirm onClick={() => { void confirm(); }}>{tr('update.confirm.ok')}</button>
      </div>
    </div>
  </div>;
}
