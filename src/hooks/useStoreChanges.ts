import { useEffect, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { isTauri } from '../ipc/commands';

/** `STORE_CHANGED_EVENT` in `src-tauri/src/events.rs`. */
export const STORE_CHANGED_EVENT = 'store-changed';
/** Refetch anyway after this long without an event (a missed emit). */
export const STORE_FALLBACK_MS = 10_000;

export interface StoreChanges {
  /** The newest `seq` the backend reported (0 before the first event, and outside Tauri). */
  headSeq: number;
  /** Changes on every event, every fallback tick and once the listener is registered: use it as the refetch dependency. */
  version: number;
}

function headOf(payload: unknown): number | undefined {
  if (typeof payload !== 'object' || payload === null) return undefined;
  const head = (payload as Record<string, unknown>).head_seq;
  return typeof head === 'number' && Number.isInteger(head) && head >= 0 ? head : undefined;
}

export function useStoreChanges(): StoreChanges {
  const [changes, setChanges] = useState<StoreChanges>({ headSeq: 0, version: 0 });
  useEffect(() => {
    if (!isTauri()) return undefined;
    let active = true;
    let unlisten: (() => void) | undefined;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const bump = (head?: number) =>
      setChanges(c => ({ headSeq: Math.max(c.headSeq, head ?? 0), version: c.version + 1 }));
    const arm = () => {
      clearTimeout(timer);
      timer = setTimeout(() => {
        if (!active) return;
        bump();
        arm();
      }, STORE_FALLBACK_MS);
    };
    arm();
    // The handler is live before `listen` resolves, so it can run after cleanup.
    listen<unknown>(STORE_CHANGED_EVENT, event => {
      if (!active) return;
      const head = headOf(event.payload);
      if (head === undefined) return;
      bump(head);
      arm();
    }).then(stop => {
      if (!active) {
        stop();
        return;
      }
      unlisten = stop;
      // A change between mount and registration sent no event to this hook.
      bump();
      arm();
    }, (err: unknown) => console.warn('store-changed listener failed; using the 10 s fallback', err));
    return () => {
      active = false;
      clearTimeout(timer);
      unlisten?.();
    };
  }, []);
  return changes;
}
