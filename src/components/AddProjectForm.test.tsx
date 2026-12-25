import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import tierFixture from '../../src-tauri/tests/fixtures/ipc/project_tier_view.json';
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

async function press(page: HTMLElement, name: string) {
  const button = [...page.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent!.trim() === name);
  expect(button, name).toBeDefined();
  await act(async () => { button!.click(); });
}

let preview: () => unknown;
let register: () => unknown;
const calls = (command: string) => tauri.invoke.mock.calls.filter(c => c[0] === command).map(c => c[1]);

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  preview = () => tierFixture.view;
  register = () => fixture.view;
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(async (command: string) => command === 'project_tier_preview' ? preview() : register());
});

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  delete internals.__TAURI_INTERNALS__;
});

describe('AddProjectForm', () => {
  it('"Next" shows the tier assessment of the typed path inline and registers nothing', async () => {
    const { page } = await render();
    const typed = '  C:\\src\\my repo\\ ';
    await type(page.querySelector('input')!, typed);
    await press(page, 'Next');
    expect(calls('project_tier_preview')).toEqual([{ path: typed }]);
    expect(page.textContent).toContain('A new project starts at: Tier 2 · Team product');
    expect(page.querySelector<HTMLInputElement>('input:checked')!.value).toBe('3');
    expect(page.querySelector('form')).toBeNull();
    expect(document.activeElement).toBe(page.querySelector('#add-project-title'));
    expect(calls('project_register')).toEqual([]);

    await press(page, 'Back');
    expect(page.querySelector('input')!.value).toBe(typed);
    expect(calls('project_register')).toEqual([]);
  });

  it('a lower tier than the start needs the second confirmation', async () => {
    const { page } = await render();
    await type(page.querySelector('input')!, 'C:\\r');
    await press(page, 'Next');
    await act(async () => { page.querySelector<HTMLInputElement>('input[value="1"]')!.click(); });
    await press(page, 'Add project');
    expect(calls('project_register')).toEqual([]);
    await press(page, 'Lower to tier 1');
    expect(calls('project_register')).toEqual([{ path: 'C:\\r', name: null, policyTier: 1, shownDigest: tierFixture.view.digest, confirmLower: true }]);
  });

  it('names the tier a removed project had in this folder', async () => {
    preview = () => ({ ...tierFixture.view, current: 3, upgrade_suggested: false });
    const { page } = await render();
    await type(page.querySelector('input')!, 'C:\\r');
    await press(page, 'Next');
    expect(page.textContent).toContain('Previously, when this folder was a project: Tier 3');
  });

  it('assesses again when the assessment changed before the registration', async () => {
    const { page, onAdded } = await render();
    await type(page.querySelector('input')!, 'C:\\r');
    await press(page, 'Next');
    register = () => { throw { code: 'assessment_changed', message: 'x' }; };
    preview = () => ({ ...tierFixture.view, suggested: 4, detector: 4, digest: 'new' });
    await press(page, 'Add project');
    expect(calls('project_tier_preview')).toHaveLength(2);
    const alert = page.querySelector('[role="alert"]')!;
    expect(alert.textContent).toBe('The assessment changed. Review it again.');
    expect(document.activeElement).toBe(alert);
    register = () => fixture.view;
    await press(page, 'Add project');
    expect(calls('project_register').at(-1)).toMatchObject({ policyTier: 4, shownDigest: 'new' });
    expect(onAdded).toHaveBeenCalledTimes(1);
  });

  it('a failed preview stays on the folder step with its message', async () => {
    preview = () => { throw { code: 'not_found', message: 'gone' }; };
    const { page } = await render();
    await type(page.querySelector('input')!, 'C:\\r');
    await press(page, 'Next');
    expect(page.querySelector('[role="alert"]')!.textContent).toBe(t('en-US', 'projects.error.not_found'));
    expect(page.querySelector('input')!.value).toBe('C:\\r');
  });

  it('sends the path unchanged and reports the registered view', async () => {
    const { page, onAdded } = await render();
    const [path, name] = [...page.querySelectorAll('input')];
    expect(path!.placeholder).toBe('C:\\src\\my-repo');
    const typed = '  C:\\src\\my repo\\ ';
    await type(path!, typed);
    await type(name!, '我的 repo');
    await press(page, 'Next');
    await press(page, 'Add project');
    expect(calls('project_register')).toEqual([{ path: typed, name: '我的 repo', policyTier: 3, shownDigest: tierFixture.view.digest, confirmLower: false }]);
    expect(onAdded).toHaveBeenCalledWith(fixture.view);
  });

  it('a name left blank sends no name, so the folder name is used', async () => {
    const { page } = await render();
    const [path, name] = [...page.querySelectorAll('input')];
    await type(path!, 'C:\\src\\my-repo');
    await type(name!, '   ');
    await press(page, 'Next');
    await press(page, 'Add project');
    expect(calls('project_register')[0]).toMatchObject({ path: 'C:\\src\\my-repo', name: null });
  });

  it('every error code has an en-US and zh-TW message', async () => {
    expect(Object.keys(PROJECT_ERROR_KEYS).sort()).toEqual([...fixture.error_codes].sort());
    for (const locale of ['en-US', 'zh-TW'] as const) {
      for (const code of PROJECT_ERROR_CODES) {
        expect(catalogs[locale][PROJECT_ERROR_KEYS[code]], `${locale} ${code}`).toBeTruthy();
        register = () => { throw { code, message: 'detail text' }; };
        const { page, onAdded } = await render(locale);
        await type(page.querySelector('input')!, 'C:\\src\\my-repo');
        await press(page, t(locale, 'projects.add.next'));
        await press(page, t(locale, 'projects.add.submit'));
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

  it('the not_found and not_repo_root messages name the refused folder kinds', () => {
    expect(t('en-US', 'projects.error.not_found', { detail: 'x' })).toContain('\\\\server\\share');
    expect(t('zh-TW', 'projects.error.not_found', { detail: 'x' })).toContain('網路路徑');
    for (const word of ['Bare', 'worktrees', 'submodules', 'safe.directory']) {
      expect(t('en-US', 'projects.error.not_repo_root', { detail: 'x' })).toContain(word);
    }
    expect(t('zh-TW', 'projects.error.not_repo_root', { detail: 'x' })).toContain('safe.directory');
  });
});
