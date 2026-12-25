import { afterEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: tauri.listen }));

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import App from '../App';
import { SettingsView, SETTINGS_SECTIONS } from './SettingsView';
import { LanguageProvider } from '../i18n/context';
import dogfoodFixture from '../../src-tauri/tests/fixtures/ipc/dogfood.json';
import policyFixture from '../../src-tauri/tests/fixtures/ipc/policy_settings_view.json';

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
      case 'projects_list': return [];
      case 'tasks_list': return [];
      case 'app_info': return { app_version: '0.1.0-alpha.0', core_version: 'x', schema_version: 1, platform: 'windows' };
      case 'update_settings_get': return { update_auto_check: true };
      default: throw { code: 'internal', message: `unmocked ${command}` };
    }
  });
}

function settingsButton(page: HTMLElement): HTMLButtonElement {
  const found = page.querySelector<HTMLButtonElement>('.sidebar-bottom button.settings-link');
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
    expect([...SETTINGS_SECTIONS]).toEqual(['agents', 'checks', 'projects', 'approvals', 'updates', 'dogfood']);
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

  it('the Approvals section renders PolicySettings and has its own nav entry', async () => {
    desktop();
    const base = tauri.invoke.getMockImplementation()!;
    tauri.invoke.mockImplementation(async (command: string, args?: unknown) => {
      if (command === 'policy_settings_load') return policyFixture.view;
      return base(command, args);
    });
    await mount(<LanguageProvider locale="en-US"><SettingsView initialSection="approvals" onClose={() => undefined}/></LanguageProvider>);
    const dialog = container!.querySelector<HTMLElement>('[role="dialog"]')!;
    const tab = [...dialog.querySelectorAll('nav button')].find(b => b.textContent === 'Approvals');
    expect(tab?.getAttribute('aria-current')).toBe('page');
    expect(dialog.querySelector('[data-policy-settings]')).not.toBeNull();
    expect(dialog.querySelectorAll('input[role="switch"]')).toHaveLength(3);
  });

  it('the Dogfood section renders DogfoodPanel', async () => {
    desktop();
    const base = tauri.invoke.getMockImplementation()!;
    tauri.invoke.mockImplementation(async (command: string, args?: unknown) => (command === 'dogfood_summary' ? dogfoodFixture.view : base(command, args)));
    await mount(<LanguageProvider locale="en-US"><SettingsView initialSection="dogfood" onClose={() => undefined}/></LanguageProvider>);
    const dialog = container!.querySelector<HTMLElement>('[role="dialog"]')!;
    const tab = [...dialog.querySelectorAll('nav button')].find(b => b.textContent === 'Dogfood');
    expect(tab?.getAttribute('aria-current')).toBe('page');
    expect(dialog.querySelectorAll('[data-dogfood-panel] [data-gate8] li')).toHaveLength(5);
  });

  it('the Updates section shows the current version and the auto-check switch', async () => {
    desktop();
    await mount(<LanguageProvider locale="en-US"><SettingsView initialSection="updates" onClose={() => undefined}/></LanguageProvider>);
    expect(container!.textContent).toContain('Current version: 0.1.0-alpha.0');
    expect(container!.querySelector<HTMLInputElement>('input[role="switch"]')?.checked).toBe(true);
  });

  describe('the update confirm dialog inside Settings', () => {
    let finish: (() => void) | undefined;
    const confirmButton = () => container!.querySelector<HTMLButtonElement>('[data-update-confirm]');
    const dialog = () => container!.querySelector<HTMLElement>('[data-update-dialog]');
    const settings = () => container!.querySelector<HTMLElement>('[data-settings-view]');
    const named = (label: string) => [...container!.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent === label || b.getAttribute('aria-label') === label);
    const escape = () => act(async () => { document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })); });

    async function sending(onClose = vi.fn()) {
      desktop();
      const base = tauri.invoke.getMockImplementation();
      tauri.invoke.mockImplementation(async (command: string, args?: unknown) => {
        if (command === 'update_check') return { current: '0.1.0-alpha.0', latest: '0.1.0-alpha.1', tag: 'v0.1.0-alpha.1', available: true };
        if (command === 'update_install') {
          await new Promise<void>(resolve => { finish = resolve; });
          throw { code: 'update_download_failed', message: 'x' };
        }
        return base?.(command, args);
      });
      await mount(<LanguageProvider locale="en-US"><SettingsView initialSection="updates" onClose={onClose}/></LanguageProvider>);
      await act(async () => named('Check for updates')?.click());
      await act(async () => named('Update now')?.click());
      await act(async () => confirmButton()?.click());
      return onClose;
    }
    const stillThereAndFailsVisibly = async () => {
      expect(dialog()).not.toBeNull();
      expect(settings()).not.toBeNull();
      await act(async () => { finish?.(); });
      expect(dialog()).not.toBeNull();
      expect(dialog()?.querySelector('[role="alert"]')?.textContent).toContain('could not be downloaded');
    };

    it('opens with focus on Cancel, not on the confirm button', async () => {
      desktop();
      const base = tauri.invoke.getMockImplementation();
      tauri.invoke.mockImplementation(async (command: string, args?: unknown) => command === 'update_check'
        ? { current: '0.1.0-alpha.0', latest: '0.1.0-alpha.1', tag: 'v0.1.0-alpha.1', available: true }
        : base?.(command, args));
      await mount(<LanguageProvider locale="en-US"><SettingsView initialSection="updates" onClose={() => undefined}/></LanguageProvider>);
      await act(async () => named('Check for updates')?.click());
      await act(async () => named('Update now')?.click());
      expect(document.activeElement).toBe(named('Cancel'));
    });

    it('Escape while sending closes neither the dialog nor Settings', async () => {
      const onClose = await sending();
      await escape();
      expect(onClose).not.toHaveBeenCalled();
      await stillThereAndFailsVisibly();
    });

    it('Escape while idle closes only the dialog', async () => {
      const onClose = await sending();
      await act(async () => { finish?.(); });
      await escape();
      expect(dialog()).toBeNull();
      expect(onClose).not.toHaveBeenCalled();
      expect(settings()).not.toBeNull();
    });

    it('switching section and the close button are disabled while sending', async () => {
      const onClose = await sending();
      const agents = named('Agents')!;
      expect(agents.disabled).toBe(true);
      expect(named('Close settings')?.disabled ?? named('Close')?.disabled).toBe(true);
      await act(async () => agents.click());
      expect(container!.querySelector('[data-adapter-settings]')).toBeNull();
      expect(onClose).not.toHaveBeenCalled();
      await stillThereAndFailsVisibly();
    });

    it('Check for updates again cannot be pressed while sending', async () => {
      await sending();
      const again = named('Check for updates')!;
      expect(again.disabled).toBe(true);
      expect(named('Update now')?.disabled).toBe(true);
      await act(async () => again.click());
      await stillThereAndFailsVisibly();
    });
  });

  it('an unknown initialSection falls back to Agents', async () => {
    desktop();
    await mount(<LanguageProvider locale="zh-TW"><SettingsView initialSection="bogus" onClose={() => undefined}/></LanguageProvider>);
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

  it('Tab stays inside the dialog and Escape closes it from anywhere in the window', async () => {
    desktop();
    const onClose = vi.fn();
    await mount(<LanguageProvider locale="en-US"><SettingsView onClose={onClose}/></LanguageProvider>);
    const dialog = container!.querySelector<HTMLElement>('[role="dialog"]')!;
    const enabled = [...dialog.querySelectorAll<HTMLElement>('button:not([disabled])')];
    const first = enabled[0]!;
    const last = enabled[enabled.length - 1]!;
    last.focus();
    await act(async () => last.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true })));
    expect(document.activeElement).toBe(first);
    await act(async () => first.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', shiftKey: true, bubbles: true, cancelable: true })));
    expect(document.activeElement).toBe(last);
    document.body.focus();
    await act(async () => window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' })));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('Escape with focus on the page body closes only the Add project dialog, not Settings', async () => {
    desktop();
    const onClose = vi.fn();
    await mount(<LanguageProvider locale="en-US"><SettingsView initialSection="projects" onClose={onClose}/></LanguageProvider>);
    const add = [...container!.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent === 'Add project')!;
    await act(async () => add.click());
    expect(container!.querySelector('[data-add-project]')).not.toBeNull();
    (document.activeElement as HTMLElement).blur();
    expect(document.activeElement).toBe(document.body);
    await act(async () => { document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })); });
    expect(container!.querySelector('[data-add-project]')).toBeNull();
    expect(container!.querySelector('[data-settings-view]')).not.toBeNull();
    expect(onClose).not.toHaveBeenCalled();
    await act(async () => { document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })); });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('Ctrl+K does not open the session switcher over Settings', async () => {
    vi.stubGlobal('requestAnimationFrame', () => 1);
    desktop();
    await mount(<App/>);
    await act(async () => settingsButton(container!).click());
    await act(async () => window.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', ctrlKey: true })));
    expect(container!.querySelector('.switcher')).toBeNull();
    expect(container!.querySelector('[data-settings-view]')).not.toBeNull();
  });
});
