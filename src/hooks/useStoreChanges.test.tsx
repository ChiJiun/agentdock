import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { STORE_CHANGED_EVENT, STORE_FALLBACK_MS, useStoreChanges, type StoreChanges } from './useStoreChanges';

const tauri = vi.hoisted(() => ({ listen: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: tauri.listen }));

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const internals = window as unknown as Record<string, unknown>;

let latest: StoreChanges | undefined;
function Probe() {
  latest = useStoreChanges();
  return null;
}

let root: Root | undefined;
async function mount() {
  root = createRoot(document.createElement('div'));
  await act(async () => root?.render(<Probe />));
}

describe('useStoreChanges (P8-6a)', () => {
  let handler: ((e: { payload: unknown }) => void) | undefined;
  const unlisten = vi.fn();

  beforeEach(() => {
    vi.useFakeTimers();
    latest = undefined;
    handler = undefined;
    tauri.listen.mockImplementation(async (_name: string, cb: typeof handler) => {
      handler = cb;
      return unlisten;
    });
  });

  afterEach(async () => {
    await act(async () => root?.unmount());
    root = undefined;
    delete internals.__TAURI_INTERNALS__;
    vi.useRealTimers();
  });

  it('outside_tauri_is_constant', async () => {
    await mount();
    await act(async () => vi.advanceTimersByTime(STORE_FALLBACK_MS * 3));
    expect(tauri.listen).not.toHaveBeenCalled();
    expect(latest).toEqual({ headSeq: 0, version: 0 });
  });

  it('event_bumps_version_even_for_the_same_head', async () => {
    internals.__TAURI_INTERNALS__ = {};
    await mount();
    expect(tauri.listen).toHaveBeenCalledTimes(1);
    expect(tauri.listen.mock.calls[0][0]).toBe(STORE_CHANGED_EVENT);
    await act(async () => handler?.({ payload: { head_seq: 42 } }));
    expect(latest).toEqual({ headSeq: 42, version: 1 });
    await act(async () => handler?.({ payload: { head_seq: 42 } }));
    expect(latest).toEqual({ headSeq: 42, version: 2 });
    await act(async () => handler?.({ payload: { head_seq: 'x' } }));
    expect(latest?.version).toBe(2);
  });

  it('fallback_after_ten_quiet_seconds_and_cleanup', async () => {
    internals.__TAURI_INTERNALS__ = {};
    await mount();
    await act(async () => vi.advanceTimersByTime(STORE_FALLBACK_MS - 1));
    expect(latest?.version).toBe(0);
    await act(async () => vi.advanceTimersByTime(1));
    expect(latest?.version).toBe(1);
    await act(async () => vi.advanceTimersByTime(STORE_FALLBACK_MS - 1));
    await act(async () => handler?.({ payload: { head_seq: 5 } }));
    await act(async () => vi.advanceTimersByTime(STORE_FALLBACK_MS - 1));
    expect(latest).toEqual({ headSeq: 5, version: 2 });
    await act(async () => root?.unmount());
    root = undefined;
    expect(unlisten).toHaveBeenCalledTimes(1);
    expect(vi.getTimerCount()).toBe(0);
  });
});
