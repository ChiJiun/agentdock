import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn(), documentDir: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
vi.mock('@tauri-apps/api/path', () => ({ documentDir: tauri.documentDir }));

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import fixture from '../../src-tauri/tests/fixtures/ipc/dogfood.json';
import { LanguageProvider } from '../i18n/context';
import { DogfoodPanel, exportFileName } from './DogfoodPanel';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
let root: Root | undefined;
let container: HTMLDivElement;
let exporting: (args: unknown) => Promise<unknown>;

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  exporting = async () => null;
  tauri.documentDir.mockResolvedValue('C:\\Users\\測試 user\\Documents');
  tauri.invoke.mockImplementation(async (command: string, args?: unknown) => {
    if (command === 'dogfood_summary') return fixture.view;
    if (command === 'dogfood_export') return exporting(args);
    throw new Error(`unmocked ${command}`);
  });
});

afterEach(() => {
  act(() => root?.unmount());
  container.remove();
  tauri.invoke.mockReset();
  tauri.documentDir.mockReset();
  delete internals.__TAURI_INTERNALS__;
});

async function mount(locale: 'en-US' | 'zh-TW' = 'en-US') {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => root?.render(<LanguageProvider locale={locale}><DogfoodPanel/></LanguageProvider>));
}

const button = (name: string) => [...container.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent === name)!;
const pathInput = () => container.querySelector<HTMLInputElement>('input[type="text"]')!;
const formatSelect = () => container.querySelector<HTMLSelectElement>('select')!;
const dialog = () => container.querySelector<HTMLElement>('[data-dogfood-confirm]');
const exportCalls = () => tauri.invoke.mock.calls.filter(c => c[0] === 'dogfood_export').map(c => c[1]);
const click = (el: HTMLElement) => act(async () => el.click());

async function typePath(value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(pathInput(), value);
    pathInput().dispatchEvent(new Event('input', { bubbles: true }));
  });
}
async function chooseFormat(value: string) {
  await act(async () => {
    formatSelect().value = value;
    formatSelect().dispatchEvent(new Event('change', { bubbles: true }));
  });
}

describe('DogfoodPanel', () => {
  it('says that text which looks like a secret is masked, in both languages', async () => {
    for (const [locale, text] of [['en-US', 'Text that looks like a secret is replaced with [REDACTED].'], ['zh-TW', '疑似機密的文字會以 [REDACTED] 取代。']] as const) {
      await mount(locale);
      expect(container.textContent).toContain(text);
      act(() => root?.unmount());
      container.remove();
    }
  });

  it('shows the summary and the gate as text', async () => {
    await mount();
    const pairs = Object.fromEntries([...container.querySelectorAll('dl > div')].map(d => [d.querySelector('dt')!.textContent, d.querySelector('dd')!.textContent]));
    expect(pairs).toEqual({
      'Tasks': '12', 'Completed': '10', 'Failed': '1', 'Cancelled': '1', 'Failure rate': '25%',
      'Median time to complete': '0:30:00', '90th percentile time to complete': '1:30:00',
      'Mean human interventions': '2.5', 'Recovered after an app interruption': '50%', 'Peak number of tasks active at the same time': '2',
    });
    const gate = [...container.querySelectorAll('[data-gate8] li')].map(li => li.textContent);
    expect(gate).toHaveLength(5);
    expect(gate.filter(line => line!.startsWith('Met: '))).toHaveLength(4);
    expect(gate[2]).toBe('Not yet: At least 2 tasks whose checks failed and later passed');
    expect(container.textContent!.toLowerCase()).not.toMatch(/quota|remaining|cost/);
  });

  it('shows a dash where there is nothing to compute, in zh-TW too', async () => {
    tauri.invoke.mockResolvedValue(fixture.empty_view);
    await mount('zh-TW');
    const values = [...container.querySelectorAll('dl dd')].map(d => d.textContent);
    expect(values).toEqual(['0', '0', '0', '0', '0%', '–', '–', '0', '–', '0']);
    expect(container.textContent).toContain('尚未達成：至少完成 10 個任務');
  });

  it('exports once with the typed path and the chosen format', async () => {
    let finish: (() => void) | undefined;
    exporting = () => new Promise(resolve => { finish = () => resolve(null); });
    await mount();
    await chooseFormat('csv');
    await typePath('D:\\記錄\\my log.csv');
    const button_ = button('Export');
    button_.focus();
    await act(async () => { button_.click(); button_.click(); });
    await click(button_);
    expect(exportCalls()).toEqual([{ format: 'csv', path: 'D:\\記錄\\my log.csv', confirmInsideRepo: false }]);
    expect(button_.getAttribute('aria-disabled')).toBe('true');
    await act(async () => finish!());
    expect(container.querySelector('[role="status"]')!.textContent).toBe('Saved to D:\\記錄\\my log.csv');
    expect(document.activeElement).toBe(button_);
    expect(button_.getAttribute('aria-disabled')).toBeNull();
  });

  it('proposes a file in Documents, outside any repository, and follows the format until the path is edited', async () => {
    await mount();
    const day = exportFileName(new Date(), 'markdown');
    expect(day).toMatch(/^AgentDock-dogfood-\d{4}-\d{2}-\d{2}\.md$/);
    expect(pathInput().value).toBe(`C:\\Users\\測試 user\\Documents\\${day}`);
    await chooseFormat('csv');
    expect(pathInput().value).toBe(`C:\\Users\\測試 user\\Documents\\${day.replace(/md$/, 'csv')}`);
    await typePath('D:\\mine.csv');
    await chooseFormat('markdown');
    expect(pathInput().value).toBe('D:\\mine.csv');
  });

  it('without a Documents folder the path stays empty and Export asks for one', async () => {
    tauri.documentDir.mockRejectedValue(new Error('none'));
    await mount();
    expect(pathInput().value).toBe('');
    await click(button('Export'));
    expect(exportCalls()).toEqual([]);
    expect(container.querySelector('[role="alert"]')!.textContent).toContain('full path');
    expect(document.activeElement).toBe(pathInput());
  });

  it('asks again only after the backend says the path is inside a repository', async () => {
    exporting = async args => {
      if (!(args as { confirmInsideRepo: boolean }).confirmInsideRepo) throw { code: 'dogfood_inside_repo', message: 'x' };
      return null;
    };
    await mount();
    await typePath('C:\\src\\repo\\log.md');
    button('Export').focus();
    await click(button('Export'));
    expect(dialog()).not.toBeNull();
    expect(dialog()!.textContent).toContain('C:\\src\\repo\\log.md');
    expect(document.activeElement?.textContent).toBe('Cancel');
    await click(button('Cancel'));
    await act(async () => { await new Promise(r => setTimeout(r, 0)); });
    expect(dialog()).toBeNull();
    expect(exportCalls()).toHaveLength(1);
    expect(document.activeElement).toBe(button('Export'));

    await click(button('Export'));
    await act(async () => { button('Save there anyway').click(); button('Save there anyway').click(); });
    expect(exportCalls().slice(1)).toEqual([
      { format: 'markdown', path: 'C:\\src\\repo\\log.md', confirmInsideRepo: false },
      { format: 'markdown', path: 'C:\\src\\repo\\log.md', confirmInsideRepo: true },
    ]);
    expect(dialog()).toBeNull();
    expect(container.querySelector('[role="status"]')!.textContent).toContain('Saved to');
  });

  it('sends the path without the spaces around it', async () => {
    await mount();
    await typePath('  D:\\my log.md \t');
    await click(button('Export'));
    expect(exportCalls()).toEqual([{ format: 'markdown', path: 'D:\\my log.md', confirmInsideRepo: false }]);
  });

  it('confirms the path and format it asked about, not later edits', async () => {
    exporting = async args => {
      if (!(args as { confirmInsideRepo: boolean }).confirmInsideRepo) throw { code: 'dogfood_inside_repo', message: 'x' };
      return null;
    };
    await mount();
    await typePath('C:\\src\\repo\\asked.md');
    await click(button('Export'));
    await typePath('C:\\src\\repo\\edited.csv');
    await chooseFormat('csv');
    expect(dialog()!.textContent).toContain('asked.md');
    await click(button('Save there anyway'));
    expect(exportCalls()[1]).toEqual({ format: 'markdown', path: 'C:\\src\\repo\\asked.md', confirmInsideRepo: true });
  });

  it('moves focus to the path when the backend refuses it', async () => {
    exporting = async () => { throw { code: 'dogfood_bad_path', message: 'x' }; };
    await mount();
    await typePath('log.md');
    button('Export').focus();
    await click(button('Export'));
    expect(exportCalls()).toHaveLength(1);
    expect(document.activeElement).toBe(pathInput());
    expect(pathInput().getAttribute('aria-invalid')).toBe('true');
    expect(document.getElementById(pathInput().getAttribute('aria-describedby')!)!.textContent).toContain('full path');
  });

  it('shows a known failure in its own words and an unknown one as a general failure', async () => {
    exporting = async () => { throw { code: 'dogfood_file_exists', message: 'raw backend text' }; };
    await mount();
    await click(button('Export'));
    const alert = () => container.querySelector('[role="alert"]')!.textContent;
    expect(alert()).toContain('file or folder with this name already exists');
    expect(alert()).not.toContain('raw backend text');
    exporting = async () => { throw new Error('boom'); };
    await click(button('Export'));
    expect(alert()).toBe('The export failed. Try again.');
  });

  it('a failed load can be retried and keeps focus', async () => {
    tauri.invoke.mockRejectedValueOnce({ code: 'starting', message: 'x' });
    await mount();
    expect(container.querySelector('[role="alert"]')!.textContent).toContain('still starting');
    const retry = button('Try again');
    retry.focus();
    await click(retry);
    expect(container.querySelectorAll('dl > div')).toHaveLength(10);
    expect(container.contains(document.activeElement)).toBe(true);
    expect(document.activeElement).not.toBe(document.body);
  });
});
