import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import fixture from '../../src-tauri/tests/fixtures/ipc/project_view.json';
import { AddProjectForm, PROJECT_ERROR_KEYS } from './AddProjectForm';
import { LanguageProvider } from '../i18n/context';
import { catalogs, t } from '../i18n/messages';
import type { Locale } from '../i18n/language';
import { PROJECT_ERROR_CODES } from '../ipc/projects';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
let root: Root | undefined;
let container: HTMLDivElement | undefined;

async function render(locale: Locale = 'en-US') {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  const onAdded = vi.fn();
  await act(async () => {
    root?.render(<LanguageProvider locale={locale}><AddProjectForm onAdded={onAdded}/></LanguageProvider>);
  });
  return { page: container, onAdded };
}

async function type(input: HTMLInputElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function submit(page: HTMLElement) {
  await act(async () => {
    page.querySelector<HTMLButtonElement>('button[type="submit"]')!.click();
  });
}

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  tauri.invoke.mockReset();
});

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  delete internals.__TAURI_INTERNALS__;
});

describe('AddProjectForm', () => {
  it('sends the path unchanged and reports the registered view', async () => {
    tauri.invoke.mockResolvedValue(fixture.view);
    const { page, onAdded } = await render();
    const [path, name] = [...page.querySelectorAll('input')];
    expect(path!.placeholder).toBe('C:\\src\\my-repo');
    const typed = '  C:\\src\\my repo\\ ';
    await type(path!, typed);
    await submit(page);
    expect(tauri.invoke).toHaveBeenCalledWith('project_register', { path: typed, name: null });
    expect(onAdded).toHaveBeenCalledWith(fixture.view);

    await type(path!, typed);
    await type(name!, '我的 repo');
    await submit(page);
    expect(tauri.invoke).toHaveBeenLastCalledWith('project_register', { path: typed, name: '我的 repo' });
  });

  it('every error code has an en-US and zh-TW message', async () => {
    expect(Object.keys(PROJECT_ERROR_KEYS).sort()).toEqual([...fixture.error_codes].sort());
    for (const locale of ['en-US', 'zh-TW'] as const) {
      for (const code of PROJECT_ERROR_CODES) {
        expect(catalogs[locale][PROJECT_ERROR_KEYS[code]], `${locale} ${code}`).toBeTruthy();
        tauri.invoke.mockRejectedValueOnce({ code, message: 'detail text' });
        const { page, onAdded } = await render(locale);
        await type(page.querySelector('input')!, 'C:\\src\\my-repo');
        await submit(page);
        const alert = page.querySelector('[role="alert"]')?.textContent;
        expect(alert, `${locale} ${code}`).toBe(t(locale, PROJECT_ERROR_KEYS[code], { detail: 'detail text' }));
        expect(onAdded).not.toHaveBeenCalled();
        act(() => root?.unmount());
        root = undefined;
        container?.remove();
      }
    }
  });

  it('the git_failed and untrusted_repo_config messages say what to check', () => {
    expect(t('en-US', 'projects.error.untrusted_repo_config', { detail: 'x' })).toMatch(/local path/);
    expect(t('zh-TW', 'projects.error.untrusted_repo_config', { detail: 'x' })).toMatch(/本機路徑/);
    expect(t('en-US', 'projects.error.git_failed', { detail: 'x' })).toMatch(/Git/);
  });
});
