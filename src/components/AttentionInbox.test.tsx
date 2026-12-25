import { afterEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import fixture from '../../src-tauri/tests/fixtures/ipc/attention_view.json';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { catalogs } from '../i18n/messages';
import type { AttentionItem } from '../ipc/attention';
import { ATTENTION_REASONS } from '../ipc/contract';
import type { ProjectView } from '../ipc/projects';
import type { TaskView } from '../ipc/tasks';
import { AttentionInbox, inboxRows, rowCounts, type InboxRow } from './AttentionInbox';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const items = fixture.view.items as AttentionItem[];
const projects: ProjectView[] = [{ project_id: 'p1', name: 'Alpha repo', local_path: 'C:\\src\\alpha', policy_tier: 1, created_at: '2026-12-01T00:00:00Z' }];
const task = (id: string, title: string, projectId = 'p1'): TaskView =>
  ({ task_id: id, project_id: projectId, title, state: 'running', interruption: null, acceptance: null, attention_reason: null });
const tasks = [...new Set(items.map(i => i.task_id))].map((id, n) => task(id, `Task ${n + 1}`));
const rows = inboxRows(items, tasks, projects);

let root: Root | undefined;
let container: HTMLDivElement | undefined;
const onSelect = vi.fn();
const onClose = vi.fn();

async function render(shown: InboxRow[] | null, { failed = false, locale = 'en-US' }: { failed?: boolean; locale?: Locale } = {}) {
  if (!container) {
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
  }
  await act(async () => { root!.render(<LanguageProvider locale={locale}><AttentionInbox rows={shown} failed={failed} onSelect={onSelect} onClose={onClose}/></LanguageProvider>); });
  return container.querySelector<HTMLElement>('[role="dialog"]')!;
}
const rowButtons = (panel: HTMLElement) => [...panel.querySelectorAll<HTMLButtonElement>('.monitor-card-main')];
const press = (key: string) => act(async () => { document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true })); });

afterEach(() => {
  act(() => root?.unmount());
  container?.remove();
  root = undefined;
  container = undefined;
  vi.clearAllMocks();
});

describe('AttentionInbox', () => {
  it('sections_in_fixed_order', async () => {
    const mixed = [...rows].reverse();
    for (const [locale, names] of [
      ['en-US', ['Needs your reply 1', 'New results to review 2', 'Running in background 1']],
      ['zh-TW', ['需要你回覆 1', '新的結果待檢視 2', '背景執行中 1']],
    ] as const) {
      const panel = await render(mixed, { locale });
      expect([...panel.querySelectorAll('h3')].map(h => h.textContent)).toEqual(names);
    }
    expect(rowCounts(mixed)).toEqual(fixture.view.counts);
  });

  it('a row names the task, the reason and the project', async () => {
    const first = rowButtons(await render(rows))[0]!;
    expect(first.textContent).toContain('Task 1');
    expect(first.textContent).toContain('Waiting for your approval');
    expect(first.textContent).toContain('Alpha repo');
    expect(rowButtons(await render(rows, { locale: 'zh-TW' }))[0]!.textContent).toContain('等你核准');
  });

  it('every reason has its own text in both languages', () => {
    for (const catalog of Object.values(catalogs)) {
      const texts = ATTENTION_REASONS.map(r => catalog[`inbox.reason.${r}`]);
      expect(texts.every(Boolean)).toBe(true);
      expect(new Set(texts).size).toBe(ATTENTION_REASONS.length);
    }
  });

  it('no_dismiss_in_tauri_mode', async () => {
    const panel = await render(rows);
    expect(panel.querySelectorAll('button')).toHaveLength(rows.length + 1);
    expect(panel.querySelector('.monitor-dismiss')).toBeNull();
  });

  it('first_row_focused_on_open, arrows move, Escape closes', async () => {
    const buttons = rowButtons(await render(rows));
    expect(document.activeElement).toBe(buttons[0]);
    await press('ArrowDown');
    expect(document.activeElement).toBe(buttons[1]);
    await press('End');
    expect(document.activeElement).toBe(buttons.at(-1));
    await press('ArrowDown');
    expect(document.activeElement).toBe(buttons.at(-1));
    await press('ArrowUp');
    expect(document.activeElement).toBe(buttons.at(-2));
    await press('Home');
    expect(document.activeElement).toBe(buttons[0]);
    await press('Escape');
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('an update never steals the focus, and keeps it in the inbox when the focused row goes away', async () => {
    let panel = await render(rows);
    await press('ArrowDown');
    const second = document.activeElement;
    panel = await render([rows[0]!, rows[1]!]);
    expect(document.activeElement).toBe(second);
    panel = await render([rows[0]!]);
    expect(document.activeElement).toBe(rowButtons(panel)[0]);
    panel = await render([]);
    expect(document.activeElement).toBe(panel);
    act(() => panel.blur());
    await render(rows);
    expect(document.activeElement).toBe(document.body);
  });

  it('pressing a row reports it', async () => {
    const panel = await render(rows);
    await act(async () => { rowButtons(panel)[1]!.click(); });
    expect(onSelect).toHaveBeenCalledExactlyOnceWith(rows[1]);
  });

  it('says whether it is empty, not read yet or could not be read', async () => {
    let panel = await render(null);
    expect(document.activeElement).toBe(panel);
    expect(panel.textContent).toContain('Reading the inbox…');
    expect(panel.textContent).not.toContain('Nothing needs you');
    panel = await render(null, { failed: true });
    expect(panel.querySelector('[role="status"]')!.textContent).toBe('The inbox could not be read. AgentDock will try again.');
    expect(panel.textContent).not.toContain('Nothing needs you');
    panel = await render([]);
    expect(panel.textContent).toContain('Nothing needs you');
    panel = await render(rows, { failed: true, locale: 'zh-TW' });
    expect(panel.textContent).toContain('收件匣讀取失敗，稍後會再試。');
    expect(rowButtons(panel)).toHaveLength(rows.length);
  });

  it('leaves out tasks of a removed project and unknown tasks', () => {
    expect(inboxRows(items, tasks, [])).toEqual([]);
    expect(inboxRows(items, tasks.slice(1), projects).map(r => r.item)).toEqual(items.slice(2));
  });
});
