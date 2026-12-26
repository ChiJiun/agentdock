import { useSyncExternalStore } from 'react';

/**
 * True while an `update_install` request is in flight (P9-4). Shared so the controls around the
 * confirm dialog (Dismiss, Check for updates, Settings sections and close) stop reacting while
 * AgentDock is downloading and verifying. Each dialog that sends holds its own token, so a
 * second dialog that unmounts idle can never clear the flag of one that is still sending.
 */
let active = 0;
let dialogs = 0;
const listeners = new Set<() => void>();
const notify = () => listeners.forEach(listener => listener());
const subscribe = (listener: () => void) => { listeners.add(listener); return () => { listeners.delete(listener); }; };

/** Marks one request as running; the returned release is idempotent. */
export function beginUpdateInstall(): () => void {
  let held = true;
  active += 1;
  notify();
  return () => {
    if (!held) return;
    held = false;
    active -= 1;
    notify();
  };
}

/** Marks an update confirm dialog as open (any other modal must not open meanwhile). */
export function registerUpdateDialog(): () => void {
  let held = true;
  dialogs += 1;
  notify();
  return () => {
    if (!held) return;
    held = false;
    dialogs -= 1;
    notify();
  };
}

/** For a callback that must know it at the moment of the click; a render uses `useUpdateDialogOpen`. */
export function isUpdateDialogOpen(): boolean { return dialogs > 0; }

export function useUpdateDialogOpen(): boolean { return useSyncExternalStore(subscribe, isUpdateDialogOpen); }

export function useUpdateInstalling(): boolean {
  return useSyncExternalStore(subscribe, () => active > 0);
}
