import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { isTauri } from './commands';

/** Mirrors `StartupStatus` in `src-tauri/src/state.rs`. */
export type StartupStatus =
  | { state: 'starting' }
  | { state: 'ready'; recovered_items: number; legacy_copied_from?: string }
  | { state: 'failed'; code: string; message: string; backup?: string; data_dir?: string }
  | { state: 'legacy_data'; legacy_dir: string; data_dir: string; legacy_found: boolean };

// IPC-only value lists (P1-4), checked against src-tauri/tests/fixtures/ipc/startup_states.json
// (`states` / `legacy_error_codes`) by the StartupBanner tests.
export const STARTUP_STATES = ['starting', 'ready', 'failed', 'legacy_data'] as const satisfies readonly StartupStatus['state'][];
export const LEGACY_ERROR_CODES = [
  'nothing_to_copy', 'target_has_database', 'legacy_in_use', 'copy_failed', 'marker_failed', 'already_decided',
  'in_progress', 'target_not_empty', 'skip_failed',
] as const;
export type LegacyErrorCode = typeof LEGACY_ERROR_CODES[number];

/** Event the Rust bootstrap emits once startup finished (ready or failed). */
export const STARTUP_EVENT = 'startup-status';

export function isStartupStatus(v: unknown): v is StartupStatus {
  if (typeof v !== 'object' || v === null) return false;
  const o = v as Record<string, unknown>;
  switch (o.state) {
    case 'starting':
      return true;
    case 'ready':
      return typeof o.recovered_items === 'number' && Number.isInteger(o.recovered_items) && o.recovered_items >= 0 &&
        (o.legacy_copied_from === undefined || typeof o.legacy_copied_from === 'string');
    case 'failed':
      return typeof o.code === 'string' && typeof o.message === 'string' &&
        (o.backup === undefined || typeof o.backup === 'string') &&
        (o.data_dir === undefined || typeof o.data_dir === 'string');
    case 'legacy_data':
      return typeof o.legacy_dir === 'string' && typeof o.data_dir === 'string' && typeof o.legacy_found === 'boolean';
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

/** "Copy old data and restart"; resolves just before the app restarts, rejects with the IPC error. */
export async function legacyDataCopy(): Promise<void> {
  await invoke('legacy_data_copy');
}

/** "Start with empty data"; resolves just before the app restarts, rejects with the IPC error. */
export async function legacyDataSkip(): Promise<void> {
  await invoke('legacy_data_skip');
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