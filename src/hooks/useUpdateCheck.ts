import { useCallback, useEffect, useRef, useState } from 'react';
import { isTauri } from '../ipc/commands';
import { updateCheck, updateSettingsGet, type UpdateStatus } from '../ipc/update';

/** About 10 s after start, then every 24 h while the app stays open (P9-4). */
export const FIRST_CHECK_DELAY_MS = 10_000;
export const CHECK_INTERVAL_MS = 24 * 60 * 60 * 1000;
/** Fired by the Settings switch so the running hook follows it without a restart. */
export const AUTO_CHECK_EVENT = 'agentdock-update-auto-check';

export function announceAutoCheck(enabled: boolean): void {
  window.dispatchEvent(new CustomEvent(AUTO_CHECK_EVENT, { detail: enabled }));
}

export interface UpdateCheckTimings { firstDelayMs?: number; intervalMs?: number }

/**
 * Background update check. Failures are silent (only the error code is logged). `available` is
 * the newest version the user has not dismissed in this run.
 */
export function useUpdateCheck(timings: UpdateCheckTimings = {}): { available: UpdateStatus | null; dismiss: () => void } {
  const { firstDelayMs = FIRST_CHECK_DELAY_MS, intervalMs = CHECK_INTERVAL_MS } = timings;
  const [auto, setAuto] = useState<boolean | null>(null);
  const [found, setFound] = useState<UpdateStatus | null>(null);
  const [dismissed, setDismissed] = useState<ReadonlySet<string>>(new Set());
  const generation = useRef(0);

  useEffect(() => {
    if (!isTauri()) return;
    let live = true;
    updateSettingsGet().then(s => live && setAuto(s.update_auto_check), () => live && setAuto(true));
    const follow = (event: Event) => setAuto((event as CustomEvent<boolean>).detail === true);
    window.addEventListener(AUTO_CHECK_EVENT, follow);
    return () => { live = false; window.removeEventListener(AUTO_CHECK_EVENT, follow); };
  }, []);

  useEffect(() => {
    if (auto !== true) return;
    const mine = ++generation.current;
    const run = () => {
      updateCheck().then(
        status => { if (generation.current === mine) setFound(status.available ? status : null); },
        (error: unknown) => console.warn('update check failed', (error as { code?: unknown } | null)?.code ?? 'unknown'),
      );
    };
    let repeat: ReturnType<typeof setInterval> | undefined;
    const first = setTimeout(() => { run(); repeat = setInterval(run, intervalMs); }, firstDelayMs);
    return () => { clearTimeout(first); clearInterval(repeat); generation.current += 1; };
  }, [auto, firstDelayMs, intervalMs]);

  const dismiss = useCallback(() => {
    if (found?.tag) setDismissed(old => new Set([...old, found.tag!]));
  }, [found]);
  const available = auto === true && found !== null && found.tag !== undefined && !dismissed.has(found.tag) ? found : null;
  return { available, dismiss };
}
