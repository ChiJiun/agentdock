import { useSyncExternalStore } from 'react';

/**
 * True while an `update_install` request is in flight (P9-4). Shared so the controls around the
 * confirm dialog (Dismiss, Check for updates, Settings sections and close) stop reacting while
 * AgentDock is downloading and verifying; the dialog is the only writer.
 */
let installing = false;
const listeners = new Set<() => void>();

export function setUpdateInstalling(next: boolean): void {
  if (installing === next) return;
  installing = next;
  listeners.forEach(listener => listener());
}

export function useUpdateInstalling(): boolean {
  return useSyncExternalStore(
    listener => { listeners.add(listener); return () => { listeners.delete(listener); }; },
    () => installing,
  );
}
