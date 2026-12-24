import { afterEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: tauri.listen }));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { StartupBanner } from './StartupBanner';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { catalogs } from '../i18n/messages';
import {
  isStartupStatus, LEGACY_ERROR_CODES, mergeStartupStatus, STARTUP_STATES, watchStartupStatus, type LegacyErrorCode,
  type StartupStatus,
} from '../ipc/startup';
import fixture from '../../src-tauri/tests/fixtures/ipc/startup_states.json';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root | undefined;
let container: HTMLDivElement | undefined;

function render(status: StartupStatus, locale: Locale = 'en-US') {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  act(() => root?.render(
    <LanguageProvider locale={locale}>
      <StartupBanner status={status}><button type="button">workspace</button></StartupBanner>
    </LanguageProvider>,
  ));
  return container;
}

function workspace(page: HTMLElement): HTMLElement {
  const el = page.querySelector<HTMLElement>('[data-startup-workspace]');
  expect(el).not.toBeNull();
  return el!;
}

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
});

describe('StartupBanner', () => {
  it('starting_text', () => {
    expect(render({ state: 'starting' }).textContent).toContain('Checking the state of your last session');
    act(() => root?.unmount());
    expect(render({ state: 'starting' }, 'zh-TW').textContent).toContain('正在檢查上次工作階段的狀態');
  });

  it('recovered_items_text', () => {
    const page = render({ state: 'ready', recovered_items: 3 });
    expect(page.querySelector('[role="status"]')?.textContent).toContain('3');
    expect(page.querySelector('[role="status"]')?.textContent).toBe(catalogs['en-US']['startup.recovered'].replace('{count}', '3'));
    expect(page.textContent).not.toContain('did not close normally');
    act(() => root?.unmount());
    const zh = render({ state: 'ready', recovered_items: 2 }, 'zh-TW');
    expect(zh.querySelector('[role="status"]')?.textContent).toBe(catalogs['zh-TW']['startup.recovered'].replace('{count}', '2'));
    expect(zh.textContent).not.toContain('沒有正常關閉');
    act(() => root?.unmount());
    const one = render({ state: 'ready', recovered_items: 1 });
    expect(one.textContent).toContain('1 item was marked');
    expect(one.textContent).not.toContain('1 items');
    act(() => root?.unmount());
    const clean = render({ state: 'ready', recovered_items: 0 });
    expect(clean.querySelector('[data-startup-banner]')).toBeNull();
    expect(workspace(clean).hasAttribute('inert')).toBe(false);
  });

  it('failed_shows_backup_as_text', () => {
    const page = render({ state: 'failed', code: 'database_corrupt', message: 'm', backup: '<b>x</b>' });
    expect(page.querySelector('b')).toBeNull();
    expect(page.textContent).toContain('<b>x</b>');
    expect(page.textContent).toContain('integrity check');
  });

  it('failed_shows_the_data_folder', () => {
    const page = render({ state: 'failed', code: 'startup_io', message: 'io: permission denied', data_dir: 'C:\\Users\\x\\AppData\\Roaming\\dev.agentdock.desktop' });
    expect(page.textContent).toContain('App data folder: C:\\Users\\x\\AppData\\Roaming\\dev.agentdock.desktop');
    expect(page.textContent).toContain('could not be created or opened');
  });

  it('failed_makes_workspace_inert', () => {
    const page = render({ state: 'failed', code: 'already_running', message: 'm' });
    expect(workspace(page).hasAttribute('inert')).toBe(true);
    expect(page.querySelector('[role="alert"]')?.textContent).toContain('Another AgentDock');
    expect(page.querySelector('[data-startup-banner]')?.closest('[inert]')).toBeNull();
  });

  it('startup_status_type_guard', () => {
    expect(isStartupStatus({ state: 'starting' })).toBe(true);
    expect(isStartupStatus({ state: 'ready', recovered_items: 0 })).toBe(true);
    expect(isStartupStatus({ state: 'failed', code: 'x', message: 'y' })).toBe(true);
    expect(isStartupStatus({ state: 'failed', code: 'x', message: 'y', backup: 'b' })).toBe(true);
    expect(isStartupStatus({ state: 'ready' })).toBe(false);
    expect(isStartupStatus({ state: 'failed', code: 'x' })).toBe(false);
    expect(isStartupStatus({ state: 'failed', code: 'x', message: 'y', backup: null })).toBe(false);
    expect(isStartupStatus({ state: 'failed', code: 'x', message: 'y', data_dir: 'd' })).toBe(true);
    expect(isStartupStatus({ state: 'failed', code: 'x', message: 'y', data_dir: 3 })).toBe(false);
    expect(isStartupStatus(null)).toBe(false);
  });

  it('a late starting answer never hides the final state', () => {
    const ready: StartupStatus = { state: 'ready', recovered_items: 1 };
    expect(mergeStartupStatus(ready, { state: 'starting' })).toEqual(ready);
    expect(mergeStartupStatus({ state: 'starting' }, ready)).toEqual(ready);
  });
});

describe('legacy_data (P1-4)', () => {
  const legacy: StartupStatus = {
    state: 'legacy_data',
    legacy_dir: 'C:\\Users\\x\\AppData\\Roaming\\<i>dev</i>',
    data_dir: 'C:\\Users\\x\\AppData\\Local\\dev.agentdock.desktop',
    legacy_found: true,
  };
  const buttons = (page: HTMLElement) => [...page.querySelectorAll<HTMLButtonElement>('[data-startup-banner] button')];
  afterEach(() => tauri.invoke.mockReset());

  it('value lists match the shared fixture', () => {
    expect(new Set(STARTUP_STATES)).toEqual(new Set(fixture.states));
    expect(new Set(LEGACY_ERROR_CODES)).toEqual(new Set(fixture.legacy_error_codes));
    expect(isStartupStatus(legacy)).toBe(true);
    expect(isStartupStatus({ state: 'legacy_data', legacy_dir: 'a' })).toBe(false);
    expect(isStartupStatus({ state: 'legacy_data', legacy_dir: 'a', data_dir: 'b' })).toBe(false);
  });

  it('shows both paths as text and both buttons; the workspace is inert', () => {
    const page = render(legacy);
    expect(page.querySelector('i')).toBeNull();
    expect(page.textContent).toContain('C:\\Users\\x\\AppData\\Roaming\\<i>dev</i>');
    expect(page.textContent).toContain('C:\\Users\\x\\AppData\\Local\\dev.agentdock.desktop');
    expect(buttons(page).map(b => b.textContent)).toEqual(['Copy old data and restart', 'Start with empty data']);
    expect(workspace(page).hasAttribute('inert')).toBe(true);
    act(() => root?.unmount());
    expect(render(legacy, 'zh-TW').textContent).toContain('複製舊資料並重新啟動');
  });

  it.each([['legacy_data_copy', 0], ['legacy_data_skip', 1]] as const)('%s is called once', async (command, index) => {
    tauri.invoke.mockResolvedValue(undefined);
    const page = render(legacy);
    await act(async () => buttons(page)[index]!.click());
    expect(tauri.invoke).toHaveBeenCalledTimes(1);
    expect(tauri.invoke).toHaveBeenCalledWith(command);
    expect(buttons(page).every(b => b.disabled)).toBe(true);
  });

  const COPY = 'Copy old data and restart';
  const SKIP = 'Start with empty data';
  const left: Partial<Record<LegacyErrorCode, string[]>> = {
    nothing_to_copy: [SKIP], target_has_database: [SKIP], marker_failed: [COPY], already_decided: [], in_progress: [],
  };
  it.each(fixture.legacy_error_codes as LegacyErrorCode[])('error %s has a message and leaves only the buttons that can succeed', async code => {
    tauri.invoke.mockRejectedValue({ code, message: 'm' });
    const page = render(legacy);
    await act(async () => buttons(page)[0]!.click());
    const alert = page.querySelector('[data-startup-banner] [role="alert"]')!.textContent!;
    expect(alert).not.toContain('error code');
    expect(buttons(page).map(b => b.textContent)).toEqual(left[code] ?? [COPY, SKIP]);
    expect(buttons(page).some(b => b.disabled)).toBe(false);
    // The pressed button keeps the focus while it is there; otherwise the button that is left,
    // otherwise the message. It never falls back to the page.
    const pressed = buttons(page).find(b => b.textContent === COPY);
    const alertEl = page.querySelector<HTMLElement>('[data-startup-banner] [role="alert"]')!;
    expect(document.activeElement).toBe(pressed ?? buttons(page)[0] ?? alertEl);
  });

  // Review r2 B1: Enter after a retryable error retries; it never turns into "start empty".
  it.each([
    ['legacy_in_use', 0, COPY], ['copy_failed', 0, COPY], ['target_not_empty', 0, COPY],
    ['nothing_to_copy', 0, SKIP], ['skip_failed', 1, SKIP],
  ] as const satisfies readonly (readonly [LegacyErrorCode, number, string])[])('after %s (button %i) the focus is on %s', async (code, index, focused) => {
    tauri.invoke.mockRejectedValue({ code, message: 'm' });
    const page = render(legacy);
    await act(async () => buttons(page)[index]!.click());
    expect((document.activeElement as HTMLElement | null)?.textContent).toBe(focused);
  });

  it('with no button left the message takes the focus', async () => {
    tauri.invoke.mockRejectedValue({ code: 'already_decided', message: 'm' });
    const page = render(legacy);
    await act(async () => buttons(page)[0]!.click());
    const alertEl = page.querySelector<HTMLElement>('[role="alert"]')!;
    expect(document.activeElement).toBe(alertEl);
    expect(alertEl.tabIndex).toBe(-1);
    expect(alertEl.textContent).toContain('another window');
  });

  it('target_not_empty names the entry in the way, as text', async () => {
    tauri.invoke.mockRejectedValue({ code: 'target_not_empty', message: '<b>adapters.json</b>' });
    const page = render(legacy);
    await act(async () => buttons(page)[0]!.click());
    expect(page.querySelector('[role="alert"] b')).toBeNull();
    expect(page.querySelector('[role="alert"]')!.textContent).toContain('<b>adapters.json</b>');
  });

  it('marker_failed says closing keeps the copied data', async () => {
    tauri.invoke.mockRejectedValue({ code: 'marker_failed', message: 'm' });
    const page = render(legacy, 'zh-TW');
    await act(async () => buttons(page)[0]!.click());
    expect(page.querySelector('[role="alert"]')!.textContent).toContain('下次啟動會使用已複製的資料');
  });

  it('an unfinished copy without old data offers only the clean-up', () => {
    const page = render({ ...legacy, legacy_found: false } as StartupStatus);
    expect(buttons(page).map(b => b.textContent)).toEqual([SKIP]);
    expect(page.textContent).toContain('did not finish');
  });

  it('a copied start names the old folder once', () => {
    const page = render({ state: 'ready', recovered_items: 0, legacy_copied_from: 'C:\\old' });
    expect(page.textContent).toContain('copied from C:\\old');
    expect(workspace(page).hasAttribute('inert')).toBe(false);
  });
});

describe('watchStartupStatus', () => {
  const internals = window as unknown as Record<string, unknown>;
  afterEach(() => {
    vi.useRealTimers();
    delete internals.__TAURI_INTERNALS__;
  });
  function setup() {
    vi.useFakeTimers();
    internals.__TAURI_INTERNALS__ = {};
    tauri.listen.mockResolvedValue(() => undefined);
  }

  it('polls startup_status every 2 s while starting and stops at the final state (event lost)', async () => {
    setup();
    tauri.invoke
      .mockResolvedValueOnce({ state: 'starting' })
      .mockResolvedValueOnce({ state: 'starting' })
      .mockResolvedValueOnce({ state: 'ready', recovered_items: 0 });
    const seen: StartupStatus[] = [];
    const stop = await watchStartupStatus(s => seen.push(s));
    expect(tauri.invoke).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(2000);
    expect(tauri.invoke).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(2000);
    expect(tauri.invoke).toHaveBeenCalledTimes(3);
    expect(seen.at(-1)).toEqual({ state: 'ready', recovered_items: 0 });
    await vi.advanceTimersByTimeAsync(10000);
    expect(tauri.invoke).toHaveBeenCalledTimes(3);
    stop();
  });

  it('stops polling after unsubscribe', async () => {
    setup();
    tauri.invoke.mockResolvedValue({ state: 'starting' });
    const stop = await watchStartupStatus(() => undefined);
    stop();
    await vi.advanceTimersByTimeAsync(10000);
    expect(tauri.invoke).toHaveBeenCalledTimes(1);
  });
});