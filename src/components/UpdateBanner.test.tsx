import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { UpdateBanner } from './UpdateBanner';
import { UpdateSettings } from './UpdateSettings';
import { useUpdateInstalling } from '../hooks/useUpdateInstalling';
import { LanguageProvider } from '../i18n/context';
import { announceAutoCheck, CHECK_INTERVAL_MS, FIRST_CHECK_DELAY_MS, SETTINGS_RETRY_MS, SETTINGS_READ_ATTEMPTS } from '../hooks/useUpdateCheck';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
let root: Root | undefined;
let container: HTMLDivElement | undefined;
let autoCheck = true;
let latest = '0.1.0-alpha.1';
let checkError: { code: string; message: string } | null = null;

const status = () => ({ current: '0.1.0-alpha.0', latest, tag: `v${latest}`, available: true });
const calls = (name: string) => tauri.invoke.mock.calls.filter(c => c[0] === name).length;

function InstallingProbe() { return <i data-installing>{String(useUpdateInstalling())}</i>; }
const installingFlag = () => container?.querySelector('[data-installing]')?.textContent;

async function mount(withSettings = false) {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => root?.render(<LanguageProvider locale="en-US"><UpdateBanner/>{withSettings && <UpdateSettings/>}<InstallingProbe/></LanguageProvider>));
}
const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
const banner = () => container?.querySelector<HTMLElement>('[data-update-banner]') ?? null;
const button = (label: string) => [...(container?.querySelectorAll('button') ?? [])].find(b => b.textContent === label || b.getAttribute('aria-label') === label);

beforeEach(() => {
  vi.useFakeTimers();
  vi.spyOn(console, 'warn').mockImplementation(() => undefined);
  autoCheck = true;
  latest = '0.1.0-alpha.1';
  checkError = null;
  internals.__TAURI_INTERNALS__ = {};
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(async (command: string) => {
    if (command === 'update_settings_get') return { update_auto_check: autoCheck };
    if (command === 'update_check') {
      if (checkError) throw checkError;
      return status();
    }
    throw { code: 'internal', message: `unmocked ${command}` };
  });
});

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  delete internals.__TAURI_INTERNALS__;
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe('UpdateBanner (P9-4)', () => {
  it('checks about 10 s after start, then every 24 h, and shows the bar', async () => {
    await mount();
    await advance(FIRST_CHECK_DELAY_MS - 1);
    expect(calls('update_check')).toBe(0);
    expect(banner()).toBeNull();
    await advance(1);
    expect(calls('update_check')).toBe(1);
    expect(banner()?.textContent).toContain('AgentDock 0.1.0-alpha.1 is available');
    await advance(CHECK_INTERVAL_MS);
    expect(calls('update_check')).toBe(2);
  });

  it('never checks while auto-check is off, and stops when the switch is turned off', async () => {
    autoCheck = false;
    await mount();
    await advance(FIRST_CHECK_DELAY_MS + CHECK_INTERVAL_MS);
    expect(calls('update_check')).toBe(0);
    act(() => announceAutoCheck(true));
    await advance(FIRST_CHECK_DELAY_MS);
    expect(calls('update_check')).toBe(1);
    act(() => announceAutoCheck(false));
    await advance(CHECK_INTERVAL_MS * 3);
    expect(calls('update_check')).toBe(1);
    expect(banner()).toBeNull();
  });

  it('turning the switch off before the first check cancels it', async () => {
    await mount();
    await advance(FIRST_CHECK_DELAY_MS - 1000);
    act(() => announceAutoCheck(false));
    await advance(CHECK_INTERVAL_MS);
    expect(calls('update_check')).toBe(0);
  });

  it('a failed check is silent: no bar, only a log of the code', async () => {
    checkError = { code: 'gh_not_authenticated', message: 'x' };
    await mount();
    await advance(FIRST_CHECK_DELAY_MS);
    expect(calls('update_check')).toBe(1);
    expect(banner()).toBeNull();
    expect(container?.textContent).toBe('false');
    expect(console.warn).toHaveBeenCalledWith('update check failed', 'gh_not_authenticated');
  });

  it('dismissing hides that version for the rest of the run, a newer version shows again', async () => {
    await mount();
    await advance(FIRST_CHECK_DELAY_MS);
    act(() => button('Dismiss')?.click());
    expect(banner()).toBeNull();
    await advance(CHECK_INTERVAL_MS);
    expect(calls('update_check')).toBe(2);
    expect(banner()).toBeNull();
    latest = '0.1.0-alpha.2';
    await advance(CHECK_INTERVAL_MS);
    expect(banner()?.textContent).toContain('0.1.0-alpha.2');
  });

  it('Update asks first; confirming calls update_install with the checked tag and disables the button meanwhile', async () => {
    let finish: (() => void) | undefined;
    const base = tauri.invoke.getMockImplementation();
    tauri.invoke.mockImplementation(async (command: string, args?: unknown) => {
      if (command === 'update_install') {
        expect(args).toEqual({ tag: 'v0.1.0-alpha.1' });
        await new Promise<void>(resolve => { finish = resolve; });
        throw { code: 'update_tasks_active', message: 'x' };
      }
      return base?.(command, args);
    });
    await mount();
    await advance(FIRST_CHECK_DELAY_MS);
    act(() => button('Update')?.click());
    const dialog = container?.querySelector('[data-update-dialog]');
    expect(dialog?.textContent).toContain('download version 0.1.0-alpha.1, verify its checksum, close');
    expect(calls('update_install')).toBe(0);
    const confirm = container?.querySelector<HTMLButtonElement>('[data-update-confirm]');
    await act(async () => { confirm?.click(); confirm?.click(); });
    expect(calls('update_install')).toBe(1);
    expect(confirm?.disabled).toBe(true);
    expect(dialog?.textContent).toContain('Downloading and verifying');
    await act(async () => { finish?.(); });
    expect(container?.querySelector('[role="alert"]')?.textContent).toBe('Tasks are still queued or running. Pause, cancel or wait for them to finish; if no task is running, restart AgentDock and try again.');
    expect(confirm?.disabled).toBe(false);
  });

  it('cancel closes the dialog without calling update_install', async () => {
    await mount();
    await advance(FIRST_CHECK_DELAY_MS);
    act(() => button('Update')?.click());
    act(() => button('Cancel')?.click());
    expect(container?.querySelector('[data-update-dialog]')).toBeNull();
    expect(calls('update_install')).toBe(0);
  });

  describe('the setting cannot be read while the backend is starting', () => {
    it('retries `starting`, and a user who turned it off gets no gh call, ever', async () => {
      let reads = 0;
      const base = tauri.invoke.getMockImplementation();
      tauri.invoke.mockImplementation(async (command: string, args?: unknown) => {
        if (command === 'update_settings_get') {
          if (reads++ === 0) throw { code: 'starting', message: 'x' };
          return { update_auto_check: false };
        }
        return base?.(command, args);
      });
      await mount();
      await advance(SETTINGS_RETRY_MS);
      expect(reads).toBe(2);
      await advance(FIRST_CHECK_DELAY_MS + CHECK_INTERVAL_MS);
      expect(calls('update_check')).toBe(0);
    });

    it('still checks once a later read says on', async () => {
      let reads = 0;
      const base = tauri.invoke.getMockImplementation();
      tauri.invoke.mockImplementation(async (command: string, args?: unknown) => {
        if (command === 'update_settings_get' && reads++ < 2) throw { code: 'starting', message: 'x' };
        return base?.(command, args);
      });
      await mount();
      await advance(SETTINGS_RETRY_MS * 2);
      await advance(FIRST_CHECK_DELAY_MS);
      expect(calls('update_check')).toBe(1);
    });

    it('gives up after a limited number of reads and stays off (fail closed)', async () => {
      const base = tauri.invoke.getMockImplementation();
      tauri.invoke.mockImplementation(async (command: string, args?: unknown) => {
        if (command === 'update_settings_get') throw { code: 'starting', message: 'x' };
        return base?.(command, args);
      });
      await mount();
      await advance(SETTINGS_RETRY_MS * (SETTINGS_READ_ATTEMPTS + 2));
      expect(calls('update_settings_get')).toBe(SETTINGS_READ_ATTEMPTS);
      // A separate act: a timer scheduled by the state the give-up set only exists after the first one ends.
      await advance(FIRST_CHECK_DELAY_MS + CHECK_INTERVAL_MS);
      expect(calls('update_check')).toBe(0);
    });

    it('a read that is still running when the switch is turned off cannot turn it back on', async () => {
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
      await act(async () => { answer?.(); });
      await advance(FIRST_CHECK_DELAY_MS + CHECK_INTERVAL_MS);
      expect(calls('update_check')).toBe(0);
    });

    it('a read that fails after the switch was changed neither retries nor undoes the choice', async () => {
      let fail: (() => void) | undefined;
      const base = tauri.invoke.getMockImplementation();
      tauri.invoke.mockImplementation(async (command: string, args?: unknown) => {
        if (command === 'update_settings_get') {
          await new Promise<void>((_, reject) => { fail = () => reject({ code: 'starting', message: 'x' }); });
        }
        return base?.(command, args);
      });
      await mount();
      act(() => announceAutoCheck(true));
      await act(async () => { fail?.(); });
      await advance(SETTINGS_RETRY_MS * 5);
      expect(calls('update_settings_get')).toBe(1);
      // The failed old read must not undo the user's "on" either.
      await advance(FIRST_CHECK_DELAY_MS);
      expect(calls('update_check')).toBe(1);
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

    it('a user action (the follow event) stops the retries and decides the setting', async () => {
      const base = tauri.invoke.getMockImplementation();
      tauri.invoke.mockImplementation(async (command: string, args?: unknown) => {
        if (command === 'update_settings_get') throw { code: 'starting', message: 'x' };
        return base?.(command, args);
      });
      await mount();
      expect(calls('update_settings_get')).toBe(1);
      act(() => announceAutoCheck(true));
      await advance(SETTINGS_RETRY_MS * 5);
      expect(calls('update_settings_get')).toBe(1);
      await advance(FIRST_CHECK_DELAY_MS);
      expect(calls('update_check')).toBe(1);
    });
  });

  it('a check that was still running when the switch went off and on again is ignored', async () => {
    let release: (() => void) | undefined;
    let first = true;
    const base = tauri.invoke.getMockImplementation();
    tauri.invoke.mockImplementation(async (command: string, args?: unknown) => {
      if (command === 'update_check' && first) {
        first = false;
        await new Promise<void>(resolve => { release = resolve; });
        return status();
      }
      if (command === 'update_check') return { current: '0.1.0-alpha.0', available: false };
      return base?.(command, args);
    });
    await mount();
    await advance(FIRST_CHECK_DELAY_MS);
    act(() => announceAutoCheck(false));
    act(() => announceAutoCheck(true));
    await act(async () => { release?.(); });
    expect(banner()).toBeNull();
  });

  it('turning the switch off hides the bar, and turning it on does not bring the old result back', async () => {
    await mount();
    await advance(FIRST_CHECK_DELAY_MS);
    expect(banner()).not.toBeNull();
    act(() => announceAutoCheck(false));
    expect(banner()).toBeNull();
    act(() => announceAutoCheck(true));
    expect(banner()).toBeNull();
  });

  describe('the confirm dialog survives while the install request runs', () => {
    let finish: (() => void) | undefined;
    let escapes = 0;
    const countEscape = (event: KeyboardEvent) => { if (event.key === 'Escape') escapes++; };
    const dialog = () => container?.querySelector<HTMLElement>('[data-update-dialog]') ?? null;
    const escape = () => act(() => { document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })); });

    async function sending() {
      const base = tauri.invoke.getMockImplementation();
      tauri.invoke.mockImplementation(async (command: string, args?: unknown) => {
        if (command === 'update_install') {
          await new Promise<void>(resolve => { finish = resolve; });
          throw { code: 'update_verify_failed', message: 'x' };
        }
        return base?.(command, args);
      });
      await mount();
      await advance(FIRST_CHECK_DELAY_MS);
      const opener = button('Update');
      opener?.focus();
      act(() => opener?.click());
      await act(async () => { container?.querySelector<HTMLButtonElement>('[data-update-confirm]')?.click(); });
      return opener;
    }
    beforeEach(() => { escapes = 0; window.addEventListener('keydown', countEscape); });
    afterEach(() => window.removeEventListener('keydown', countEscape));

    async function failsVisibly() {
      await act(async () => { finish?.(); });
      expect(dialog()).not.toBeNull();
      expect(dialog()?.querySelector('[role="alert"]')?.textContent).toContain('could not be verified');
    }

    it('opens with focus on Cancel, never on the confirm button', async () => {
      await mount();
      await advance(FIRST_CHECK_DELAY_MS);
      act(() => button('Update')?.click());
      expect(document.activeElement).toBe(button('Cancel'));
      expect(document.activeElement?.hasAttribute('data-update-confirm')).toBe(false);
    });

    it('Tab cycles inside the dialog only', async () => {
      await mount();
      await advance(FIRST_CHECK_DELAY_MS);
      act(() => button('Update')?.click());
      const cancel = button('Cancel')!;
      const confirm = container!.querySelector<HTMLButtonElement>('[data-update-confirm]')!;
      confirm.focus();
      act(() => { confirm.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true })); });
      expect(document.activeElement).toBe(cancel);
      act(() => { cancel.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', shiftKey: true, bubbles: true, cancelable: true })); });
      expect(document.activeElement).toBe(confirm);
    });

    it('Escape while sending changes nothing; Escape while idle closes only the dialog and never reaches the page', async () => {
      await sending();
      escape();
      expect(dialog()).not.toBeNull();
      await failsVisibly();
      expect(escapes).toBe(0);
      escape();
      expect(dialog()).toBeNull();
      expect(escapes).toBe(0);
    });

    it('Dismiss cannot be used while sending', async () => {
      await sending();
      const dismiss = button('Dismiss') as HTMLButtonElement;
      expect(dismiss.disabled).toBe(true);
      act(() => dismiss.click());
      expect(banner()).not.toBeNull();
      await failsVisibly();
    });

    it('the bar disappearing (switch turned off) does not take the dialog with it', async () => {
      await sending();
      act(() => announceAutoCheck(false));
      expect(banner()).toBeNull();
      await failsVisibly();
    });

    it('Update in the bar is disabled while sending, and pressing it then turning auto-check off keeps the dialog and its failure', async () => {
      await sending();
      const again = button('Update') as HTMLButtonElement;
      expect(again.disabled).toBe(true);
      act(() => again.click());
      act(() => announceAutoCheck(false));
      expect(banner()).toBeNull();
      await failsVisibly();
    });

    it('after a failure focus leaves the (re-enabled) confirm button for the failure text', async () => {
      await mount();
      await advance(FIRST_CHECK_DELAY_MS);
      const base = tauri.invoke.getMockImplementation();
      tauri.invoke.mockImplementation(async (command: string, args?: unknown) => {
        if (command === 'update_install') {
          await new Promise<void>(resolve => { finish = resolve; });
          throw { code: 'update_verify_failed', message: 'x' };
        }
        return base?.(command, args);
      });
      act(() => button('Update')?.click());
      const confirm = container!.querySelector<HTMLButtonElement>('[data-update-confirm]')!;
      confirm.focus();
      expect(document.activeElement).toBe(confirm);
      await act(async () => confirm.click());
      await act(async () => { finish?.(); });
      expect(document.activeElement?.hasAttribute('data-update-confirm')).toBe(false);
      expect(document.activeElement).toBe(dialog()?.querySelector('[role="alert"]'));
    });

    it('the flag drops when the sending dialog unmounts, and stays up when another dialog unmounts idle', async () => {
      await mount(true);
      await advance(FIRST_CHECK_DELAY_MS);
      expect(installingFlag()).toBe('false');
      await act(async () => button('Check for updates')?.click());
      await act(async () => button('Update now')?.click());
      const base = tauri.invoke.getMockImplementation();
      tauri.invoke.mockImplementation(async (command: string, args?: unknown) => {
        if (command === 'update_install') { await new Promise<void>(resolve => { finish = resolve; }); throw { code: 'update_verify_failed', message: 'x' }; }
        return base?.(command, args);
      });
      act(() => button('Update')?.click());
      expect(container!.querySelectorAll('[data-update-dialog]').length).toBe(2);
      const [bannerDialog, settingsDialog] = [...container!.querySelectorAll<HTMLElement>('[data-update-dialog]')];
      expect(settingsDialog!.closest('.update-settings')).not.toBeNull();
      await act(async () => bannerDialog!.querySelector<HTMLButtonElement>('[data-update-confirm]')?.click());
      expect(installingFlag()).toBe('true');
      act(() => [...settingsDialog!.querySelectorAll('button')].find(b => b.textContent === 'Cancel')?.click());
      expect(container!.querySelectorAll('[data-update-dialog]').length).toBe(1);
      expect(installingFlag()).toBe('true');
      // The sending dialog goes away mid-request (its page unmounts): the flag must not stay stuck.
      const other = document.createElement('div');
      const otherRoot = createRoot(other);
      await act(async () => otherRoot.render(<InstallingProbe/>));
      expect(other.textContent).toBe('true');
      act(() => root?.unmount());
      expect(other.textContent).toBe('false');
      act(() => otherRoot.unmount());
      root = createRoot(container!);
    });

    it('the page behind the dialog is inert, and focus returns to the opener when it closes', async () => {
      const opener = await sending();
      expect(banner()?.inert).toBe(true);
      await failsVisibly();
      act(() => button('Cancel')?.click());
      expect(dialog()).toBeNull();
      expect(Boolean(banner()?.inert)).toBe(false);
      expect(document.activeElement).toBe(opener);
    });
  });
});
