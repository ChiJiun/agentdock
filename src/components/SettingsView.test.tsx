import { afterEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: tauri.listen }));

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import App from '../App';
import { SettingsView, SETTINGS_SECTIONS } from './SettingsView';
import { LanguageProvider } from '../i18n/context';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
let root: Root | undefined;
let container: HTMLDivElement | undefined;

function mount(node: React.ReactNode) {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  return act(async () => root?.render(node));
}

function desktop() {
  internals.__TAURI_INTERNALS__ = {};
  tauri.listen.mockResolvedValue(() => undefined);
  tauri.invoke.mockImplementation(async (command: string) => {
    switch (command) {
      case 'startup_status': return { state: 'ready', recovered_items: 0 };
      case 'adapters_list': return { version: 1, adapters: [] };
      case 'adapters_discover': return [];
      default: throw { code: 'internal', message: `unmocked ${command}` };
    }
  });
}

function settingsButton(page: HTMLElement): HTMLButtonElement {
  const found = page.querySelector<HTMLButtonElement>('button.settings-link');
  if (!found) throw new Error('no Settings button');
  return found;
}

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  tauri.invoke.mockReset();
  tauri.listen.mockReset();
  delete internals.__TAURI_INTERNALS__;
  vi.unstubAllGlobals();
  window.localStorage.clear();
});

describe('SettingsView', () => {
  it('has the Agents section, which renders AdapterSettings, and closes on Escape', async () => {
    expect([...SETTINGS_SECTIONS]).toEqual(['agents']);
    desktop();
    const onClose = vi.fn();
    await mount(<LanguageProvider locale="en-US"><SettingsView onClose={onClose}/></LanguageProvider>);
    const dialog = container!.querySelector<HTMLElement>('[role="dialog"]')!;
    expect(dialog.getAttribute('aria-modal')).toBe('true');
    expect(dialog.getAttribute('aria-labelledby')).toBeTruthy();
    expect(dialog.contains(document.activeElement)).toBe(true);
    const tab = [...dialog.querySelectorAll('nav button')].find(b => b.textContent === 'Agents');
    expect(tab?.getAttribute('aria-current')).toBe('page');
    expect(dialog.querySelector('[data-adapter-settings]')).not.toBeNull();
    await act(async () => dialog.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('an unknown initialSection falls back to Agents', async () => {
    desktop();
    await mount(<LanguageProvider locale="zh-TW"><SettingsView initialSection="projects" onClose={() => undefined}/></LanguageProvider>);
    expect(container!.querySelector('[data-adapter-settings]')).not.toBeNull();
    expect(container!.textContent).toContain('Agent');
  });

  it('the Settings button stays disabled in the browser preview', async () => {
    vi.stubGlobal('requestAnimationFrame', () => 1);
    await mount(<App/>);
    expect(settingsButton(container!).disabled).toBe(true);
    expect(container!.querySelector('[role="dialog"][data-settings-view]')).toBeNull();
    expect(tauri.invoke).not.toHaveBeenCalled();
  });

  it('the Settings button opens it in desktop mode and focus returns to the button on close', async () => {
    vi.stubGlobal('requestAnimationFrame', () => 1);
    desktop();
    await mount(<App/>);
    const open = settingsButton(container!);
    expect(open.disabled).toBe(false);
    await act(async () => open.click());
    const dialog = container!.querySelector<HTMLElement>('[role="dialog"][data-settings-view]');
    expect(dialog).not.toBeNull();
    expect(dialog!.querySelector('[data-adapter-settings]')).not.toBeNull();
    const close = dialog!.querySelector<HTMLButtonElement>('button[data-settings-close]')!;
    await act(async () => close.click());
    expect(container!.querySelector('[data-settings-view]')).toBeNull();
    expect(document.activeElement).toBe(settingsButton(container!));
  });
});
