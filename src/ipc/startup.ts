import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { isTauri } from './commands';

/** Mirrors `StartupStatus` in `src-tauri/src/state.rs`. */
export type StartupStatus =
  | { state: 'starting' }
  | { state: 'ready'; recovered_items: number }
  | { state: 'failed'; code: string; message: string; backup?: string; data_dir?: string };

/** Event the Rust bootstrap emits once startup finished (ready or failed). */
export const STARTUP_EVENT = 'startup-status';

export function isStartupStatus(v: unknown): v is StartupStatus {
  if (typeof v !== 'object' || v === null) return false;
  const o = v as Record<string, unknown>;
  switch (o.state) {
    case 'starting':
      return true;
    case 'ready':
      return typeof o.recovered_items === 'number' && Number.isInteger(o.recovered_items) && o.recovered_items >= 0;
    case 'failed':
      return typeof o.code === 'string' && typeof o.message === 'string' &&
        (o.backup === undefined || typeof o.backup === 'string') &&
        (o.data_dir === undefined || typeof o.data_dir === 'string');
    default:
      return false;
  }
}

export async function startupStatus(): Promise<StartupStatus> {
  if (!isTauri()) {
    throw new Error('startup_status unavailable: not running inside Tauri');
  }
  const result: unknown = await invoke('startup_status');
  if (!isStartupStatus(result)) {
    throw new Error('startup_status returned an unexpected shape');
  }
  return result;
}

/**
 * Startup ends once (ready or failed) and never goes back to `starting`. A `starting` answer that
 * arrives after the final event (the command raced the event) must not hide the final state.
 */
export function mergeStartupStatus(previous: StartupStatus, next: StartupStatus): StartupStatus {
  return previous.state !== 'starting' && next.state === 'starting' ? previous : next;
}

/** How often `startup_status` is asked again while startup is still running. */
export const STARTUP_POLL_MS = 2000;

/**
 * Listens for the startup event first, then asks once, and keeps asking every
 * {@link STARTUP_POLL_MS} while the answer is `starting` (the event may have been sent before the
 * listener existed, or its emit may have failed). Stops at the first final state. Returns the
 * unsubscribe function.
 */
export async function watchStartupStatus(onStatus: (status: StartupStatus) => void): Promise<() => void> {
  let done = false;
  let timer: ReturnType<typeof setInterval> | undefined;
  const deliver = (status: StartupStatus) => {
    if (done) return;
    onStatus(status);
    if (status.state !== 'starting') {
      done = true;
      if (timer !== undefined) clearInterval(timer);
    }
  };
  const unlisten = await listen<unknown>(STARTUP_EVENT, event => {
    if (isStartupStatus(event.payload)) deliver(event.payload);
  });
  const poll = async () => {
    try {
      deliver(await startupStatus());
    } catch {
      // Keep showing `starting`; the next poll or the event delivers the final state.
    }
  };
  await poll();
  if (!done) timer = setInterval(() => void poll(), STARTUP_POLL_MS);
  return () => {
    done = true;
    if (timer !== undefined) clearInterval(timer);
    unlisten();
  };
}