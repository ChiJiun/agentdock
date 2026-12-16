import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, StrictMode } from 'react';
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
async function mount(strict = false) {
  root = createRoot(document.createElement('div'));
  await act(async () => root?.render(strict ? <StrictMode><Probe /></StrictMode> : <Probe />));
}

async function unmount() {
  await act(async () => root?.unmount());
  root = undefined;
}

/** `listen` resolves only when the test calls `resolve`. */
function deferListen(stop: () => void) {
  let resolve: (() => void) | undefined;
  let handler: ((e: { payload: unknown }) => void) | undefined;
  tauri.listen.mockImplementationOnce((_name: string, cb: typeof handler) => {
    handler = cb;
    return new Promise(r => { resolve = () => r(stop); });
  });
  return {
    send: (head: number) => handler?.({ payload: { head_seq: head } }),
    resolve: async () => act(async () => resolve?.()),
  };
}

describe('useStoreChanges (P8-6a)', () => {
  let handler: ((e: { payload: unknown }) => void) | undefined;
  const unlisten = vi.fn();

  beforeEach(() => {
    vi.useFakeTimers();
    unlisten.mockClear();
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
    expect(latest).toEqual({ headSeq: 0, version: 1 });
    await act(async () => handler?.({ payload: { head_seq: 42 } }));
    expect(latest).toEqual({ headSeq: 42, version: 2 });
    await act(async () => handler?.({ payload: { head_seq: 42 } }));
    expect(latest).toEqual({ headSeq: 42, version: 3 });
    await act(async () => handler?.({ payload: { head_seq: 'x' } }));
    expect(latest?.version).toBe(3);
  });

  it('registration_refetches_once', async () => {
    internals.__TAURI_INTERNALS__ = {};
    const listen = deferListen(unlisten);
    await mount();
    expect(latest?.version).toBe(0);
    await listen.resolve();
    expect(latest).toEqual({ headSeq: 0, version: 1 });
  });

  it('head_seq_never_goes_back', async () => {
    internals.__TAURI_INTERNALS__ = {};
    await mount();
    await act(async () => handler?.({ payload: { head_seq: 10 } }));
    await act(async () => handler?.({ payload: { head_seq: 5 } }));
    expect(latest).toEqual({ headSeq: 10, version: 3 });
  });

  it('late_listen_after_unmount_leaves_no_timer_and_stops_once', async () => {
    internals.__TAURI_INTERNALS__ = {};
    const stop = vi.fn();
    const listen = deferListen(stop);
    await mount();
    await unmount();
    expect(vi.getTimerCount()).toBe(0);
    await act(async () => listen.send(9));
    await listen.resolve();
    expect(stop).toHaveBeenCalledTimes(1);
    expect(vi.getTimerCount()).toBe(0);
    await act(async () => vi.advanceTimersByTime(STORE_FALLBACK_MS * 5));
    expect(vi.getTimerCount()).toBe(0);
    expect(latest?.version).toBe(0);
  });

  it('strict_mode_keeps_one_handler', async () => {
    internals.__TAURI_INTERNALS__ = {};
    const live = new Set<(e: { payload: unknown }) => void>();
    tauri.listen.mockImplementation(async (_name: string, cb: (e: { payload: unknown }) => void) => {
      live.add(cb);
      return () => live.delete(cb);
    });
    await mount(true);
    expect(tauri.listen).toHaveBeenCalledTimes(2);
    expect(live.size).toBe(1);
    const before = latest?.version ?? 0;
    await act(async () => live.forEach(cb => cb({ payload: { head_seq: 3 } })));
    expect(latest).toEqual({ headSeq: 3, version: before + 1 });
    await unmount();
    expect(live.size).toBe(0);
  });

  it('fallback_after_ten_quiet_seconds_and_cleanup', async () => {
    internals.__TAURI_INTERNALS__ = {};
    await mount();
    await act(async () => vi.advanceTimersByTime(STORE_FALLBACK_MS - 1));
    expect(latest?.version).toBe(1);
    await act(async () => vi.advanceTimersByTime(1));
    expect(latest?.version).toBe(2);
    await act(async () => vi.advanceTimersByTime(STORE_FALLBACK_MS - 1));
    await act(async () => handler?.({ payload: { head_seq: 5 } }));
    await act(async () => vi.advanceTimersByTime(STORE_FALLBACK_MS - 1));
    expect(latest).toEqual({ headSeq: 5, version: 3 });
    await act(async () => root?.unmount());
    root = undefined;
    expect(unlisten).toHaveBeenCalledTimes(1);
    expect(vi.getTimerCount()).toBe(0);
  });
});
