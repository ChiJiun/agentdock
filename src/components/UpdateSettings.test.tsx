import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { UpdateSettings } from './UpdateSettings';
import { LanguageProvider } from '../i18n/context';
import { AUTO_CHECK_EVENT, announceAutoCheck, SETTINGS_READ_ATTEMPTS, SETTINGS_RETRY_MS } from '../hooks/useUpdateCheck';
import { UPDATE_ERROR_CODES } from '../ipc/update';
import { catalogs } from '../i18n/messages';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
let root: Root | undefined;
let container: HTMLDivElement | undefined;
let checkResult: unknown;
let checkError: { code: string; message: string } | null;

async function mount(locale: 'en-US' | 'zh-TW' = 'en-US') {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => root?.render(<LanguageProvider locale={locale}><UpdateSettings/></LanguageProvider>));
}
const text = () => container?.textContent ?? '';
const button = (label: string) => [...(container?.querySelectorAll('button') ?? [])].find(b => b.textContent === label);
const calls = (name: string) => tauri.invoke.mock.calls.filter(c => c[0] === name).length;
const click = (label: string) => act(async () => { button(label)?.click(); });

beforeEach(() => {
  checkError = null;
  checkResult = { current: '0.1.0-alpha.0', available: false };
  internals.__TAURI_INTERNALS__ = {};
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(async (command: string, args?: unknown) => {
    switch (command) {
      case 'app_info': return { app_version: '0.1.0-alpha.0', core_version: 'x', schema_version: 1, platform: 'windows' };
      case 'update_settings_get': return { update_auto_check: true };
      case 'update_settings_set': return { update_auto_check: (args as { updateAutoCheck: boolean }).updateAutoCheck };
      case 'update_check':
        if (checkError) throw checkError;
        return checkResult;
      default: throw { code: 'internal', message: `unmocked ${command}` };
    }
  });
});

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  delete internals.__TAURI_INTERNALS__;
});

describe('UpdateSettings (P9-4)', () => {
  it('shows the current version and the three manual results', async () => {
    await mount();
    expect(text()).toContain('Current version: 0.1.0-alpha.0');
    await click('Check for updates');
    expect(text()).toContain('You are on the latest version.');
    checkResult = { current: '0.1.0-alpha.0', latest: '0.1.0-alpha.1', tag: 'v0.1.0-alpha.1', available: true };
    await click('Check for updates');
    expect(text()).toContain('Version 0.1.0-alpha.1 is available.');
    expect(button('Update now')).toBeDefined();
    checkError = { code: 'gh_not_found', message: 'x' };
    await click('Check for updates');
    expect(container?.querySelector('[role="alert"]')?.textContent).toContain('Install it from https://cli.github.com');
    expect(button('Update now')).toBeUndefined();
  });

  it('tells the user to run gh auth login when gh is not signed in', async () => {
    checkError = { code: 'gh_not_authenticated', message: 'x' };
    await mount();
    await click('Check for updates');
    expect(container?.querySelector('[role="alert"]')?.textContent).toContain('gh auth login');
  });

  it('Update now confirms first and passes only the checked tag', async () => {
    checkResult = { current: '0.1.0-alpha.0', latest: '0.1.0-alpha.1', tag: 'v0.1.0-alpha.1', available: true };
    await mount();
    await click('Check for updates');
    await click('Update now');
    expect(calls('update_install')).toBe(0);
    expect(container?.querySelector('[data-update-dialog]')?.textContent).toContain('close, and install it');
    tauri.invoke.mockImplementationOnce(async () => { throw { code: 'update_tasks_active', message: 'x' }; });
    await act(async () => { container?.querySelector<HTMLButtonElement>('[data-update-confirm]')?.click(); });
    expect(tauri.invoke).toHaveBeenLastCalledWith('update_install', { tag: 'v0.1.0-alpha.1' });
    expect(container?.querySelector('[role="alert"]')?.textContent).toContain('Pause, cancel or wait for them to finish');
  });

  it('the auto-check switch saves the setting and tells the running check', async () => {
    const seen: boolean[] = [];
    const listener = (e: Event) => seen.push((e as CustomEvent<boolean>).detail);
    window.addEventListener(AUTO_CHECK_EVENT, listener);
    await mount();
    const toggle = container?.querySelector<HTMLInputElement>('input[role="switch"]');
    expect(toggle?.checked).toBe(true);
    await act(async () => { toggle?.click(); });
    expect(tauri.invoke).toHaveBeenCalledWith('update_settings_set', { updateAutoCheck: false });
    expect(toggle?.checked).toBe(false);
    expect(seen).toEqual([false]);
    window.removeEventListener(AUTO_CHECK_EVENT, listener);
  });

  it('has zh-TW text for every section string and every error code', async () => {
    await mount('zh-TW');
    expect(text()).toContain('目前版本：0.1.0-alpha.0');
    expect(button('檢查更新')).toBeDefined();
    for (const code of UPDATE_ERROR_CODES) expect(catalogs['zh-TW'][`update.error.${code}` as keyof typeof catalogs['zh-TW']]).toMatch(/\S/);
  });

  it('the switch is disabled while the new value is being saved, and a failed read never reads as on', async () => {
    let release: (() => void) | undefined;
    const base = tauri.invoke.getMockImplementation();
    tauri.invoke.mockImplementation(async (command: string, args?: unknown) => {
      if (command === 'update_settings_set') {
        await new Promise<void>(resolve => { release = resolve; });
      }
      return base?.(command, args);
    });
    await mount();
    const toggle = container?.querySelector<HTMLInputElement>('input[role="switch"]');
    await act(async () => { toggle?.click(); });
    expect(toggle?.disabled).toBe(true);
    await act(async () => { release?.(); });
    expect(toggle?.disabled).toBe(false);
    expect(toggle?.checked).toBe(false);

    act(() => root?.unmount());
    container?.remove();
    tauri.invoke.mockImplementation(async (command: string, args?: unknown) => {
      if (command === 'update_settings_get') throw { code: 'starting', message: 'x' };
      return base?.(command, args);
    });
    await mount();
    const unread = container?.querySelector<HTMLInputElement>('input[role="switch"]');
    expect(unread?.checked).toBe(false);
    expect(unread?.disabled).toBe(true);
  });

  describe('reading the setting while the backend starts', () => {
    const switchInput = () => container?.querySelector<HTMLInputElement>('input[role="switch"]');
    const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
    beforeEach(() => vi.useFakeTimers());
    afterEach(() => vi.useRealTimers());

    it('retries a failed read, then shows the saved value', async () => {
      let reads = 0;
      const base = tauri.invoke.getMockImplementation();
      tauri.invoke.mockImplementation(async (command: string, args?: unknown) => {
        if (command === 'update_settings_get') {
          if (reads++ < 2) throw { code: 'starting', message: 'x' };
          return { update_auto_check: false };
        }
        return base?.(command, args);
      });
      await mount();
      expect(switchInput()?.disabled).toBe(true);
      await advance(SETTINGS_RETRY_MS * 2);
      expect(reads).toBe(3);
      expect(switchInput()?.disabled).toBe(false);
      expect(switchInput()?.checked).toBe(false);
    });

    it('unmounting while a retry is waiting stops the reads', async () => {
      const base = tauri.invoke.getMockImplementation();
      tauri.invoke.mockImplementation(async (command: string, args?: unknown) => {
        if (command === 'update_settings_get') throw { code: 'starting', message: 'x' };
        return base?.(command, args);
      });
      await mount();
      expect(calls('update_settings_get')).toBe(1);
      act(() => root?.unmount());
      await advance(SETTINGS_RETRY_MS * 5);
      expect(calls('update_settings_get')).toBe(1);
      root = createRoot(container!);
    });

    it('gives up after a limited number of reads and the switch stays disabled and off', async () => {
      const base = tauri.invoke.getMockImplementation();
      tauri.invoke.mockImplementation(async (command: string, args?: unknown) => {
        if (command === 'update_settings_get') throw { code: 'starting', message: 'x' };
        return base?.(command, args);
      });
      await mount();
      await advance(SETTINGS_RETRY_MS * (SETTINGS_READ_ATTEMPTS + 2));
      expect(calls('update_settings_get')).toBe(SETTINGS_READ_ATTEMPTS);
      expect(switchInput()?.disabled).toBe(true);
      expect(switchInput()?.checked).toBe(false);
    });

    it('a read that was issued before a newer choice never overwrites it', async () => {
      let answer: (() => void) | undefined;
      const base = tauri.invoke.getMockImplementation();
      tauri.invoke.mockImplementation(async (command: string, args?: unknown) => {
        if (command === 'update_settings_get') {
          await new Promise<void>(resolve => { answer = resolve; });
          return { update_auto_check: true };
        }
        return base?.(command, args);
      });
      await mount();
      act(() => announceAutoCheck(false));
      expect(switchInput()?.checked).toBe(false);
      await act(async () => { answer?.(); });
      expect(switchInput()?.checked).toBe(false);
      expect(switchInput()?.disabled).toBe(false);
    });
  });
});
