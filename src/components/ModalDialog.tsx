import { useEffect, useRef, type KeyboardEvent, type ReactNode } from 'react';
import { FOCUSABLE, makeOutsideInert } from '../lib/modal';

export interface ModalDialogProps {
  /** Id of the heading inside `children`; becomes `aria-labelledby`. */
  titleId: string;
  onClose: () => void;
  /** False while a request is running: Escape is then swallowed and does not close. */
  canClose?: boolean;
  /** False when the shell already makes the rest of the page inert (the New task flow in DesktopApp). */
  outsideInert?: boolean;
  /** A `data-*` attribute name set on the backdrop, for the shell to find this dialog. */
  marker?: string;
  children: ReactNode;
}

/**
 * Shared shell of the smaller modal dialogs: `role="dialog"`, `aria-modal`, `aria-labelledby`, the rest of the page
 * inert, Escape closes only this dialog, Tab stays inside, and focus returns to the opener on close.
 */
export function ModalDialog({ titleId, onClose, canClose = true, outsideInert = true, marker, children }: ModalDialogProps) {
  const backdrop = useRef<HTMLDivElement>(null);
  const dialog = useRef<HTMLElement>(null);
  const close = useRef(onClose);
  const closable = useRef(canClose);
  close.current = onClose;
  closable.current = canClose;

  useEffect(() => {
    const opener = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    dialog.current?.focus();
    const restore = outsideInert && backdrop.current ? makeOutsideInert(backdrop.current) : undefined;
    // A focused button that unmounts leaves focus on <body>, where the dialog's own key handler is not reached.
    // Capture phase on window and stopImmediatePropagation, so a page-level Escape handler behind the dialog
    // (SettingsView) never sees the key.
    const lost = (event: globalThis.KeyboardEvent) => {
      if (event.target !== document.body || event.isComposing) return;
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopImmediatePropagation();
        if (closable.current) close.current();
      } else if (event.key === 'Tab') {
        event.preventDefault();
        event.stopImmediatePropagation();
        dialog.current?.focus();
      }
    };
    window.addEventListener('keydown', lost, true);
    return () => {
      window.removeEventListener('keydown', lost, true);
      restore?.();
      setTimeout(() => {
        const active = document.activeElement;
        if (opener?.isConnected && (active === null || active === document.body)) opener.focus();
      }, 0);
    };
  }, [outsideInert]);

  function onKeyDown(event: KeyboardEvent<HTMLElement>) {
    if (event.nativeEvent.isComposing) return;
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      if (closable.current) close.current();
      return;
    }
    if (event.key !== 'Tab') return;
    const root = dialog.current;
    if (!root) return;
    const focusable = [...root.querySelectorAll<HTMLElement>(FOCUSABLE)];
    if (focusable.length === 0) { event.preventDefault(); return; }
    const first = focusable[0]!;
    const last = focusable[focusable.length - 1]!;
    const outside = !root.contains(document.activeElement) || document.activeElement === root;
    if (event.shiftKey && (document.activeElement === first || outside)) { event.preventDefault(); last.focus(); }
    else if (!event.shiftKey && (document.activeElement === last || outside)) { event.preventDefault(); first.focus(); }
  }

  const markerProps = marker === undefined ? {} : { [marker]: '' };
  return <div ref={backdrop} className="switcher-backdrop" {...markerProps}>
    <section ref={dialog} tabIndex={-1} className="switcher" role="dialog" aria-modal="true" aria-labelledby={titleId} onKeyDown={onKeyDown}>
      {children}
    </section>
  </div>;
}
