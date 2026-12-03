import { afterEach, describe, expect, it } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { StartupBanner } from './StartupBanner';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { isStartupStatus, mergeStartupStatus, type StartupStatus } from '../ipc/startup';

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
    expect(page.textContent).toContain('did not close normally');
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
    expect(isStartupStatus(null)).toBe(false);
  });

  it('a late starting answer never hides the final state', () => {
    const ready: StartupStatus = { state: 'ready', recovered_items: 1 };
    expect(mergeStartupStatus(ready, { state: 'starting' })).toEqual(ready);
    expect(mergeStartupStatus({ state: 'starting' }, ready)).toEqual(ready);
  });
});
