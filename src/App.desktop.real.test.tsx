import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => undefined }));
vi.mock('./components/AdapterSettings', () => ({ AdapterSettings: () => null }));

import { StrictMode, act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import App from './App';
import { DEFAULT_SETTINGS, saveLanguageSettings } from './i18n/language';
import type { TaskView } from './ipc/tasks';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const internals = window as unknown as Record<string, unknown>;
let root: Root | undefined;
let container: HTMLDivElement | undefined;
const flush = () => act(async () => { await new Promise(r => setTimeout(r, 0)); await new Promise(r => setTimeout(r, 0)); });
const task = (id: string, title: string): TaskView =>
  ({ task_id: id, project_id: 'p1', title, state: 'running', interruption: null, acceptance: null, attention_reason: null });

beforeEach(() => {
  window.localStorage.clear();
  saveLanguageSettings({ ...DEFAULT_SETTINGS, global: { ...DEFAULT_SETTINGS.global, uiLocale: 'en-US' } });
  internals.__TAURI_INTERNALS__ = {};
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(async (command: string) => {
    switch (command) {
      case 'startup_status': return { state: 'ready', recovered_items: 0 };
      case 'projects_list': return [{ project_id: 'p1', name: 'Alpha', local_path: 'C:\\a', policy_tier: 1, created_at: '2026-12-01T00:00:00Z' }];
      case 'tasks_list': return [task('t1', 'First'), task('t2', 'Second')];
      case 'approvals_pending': return [];
      default: throw { code: 'internal', message: 'not under test' };
    }
  });
});
afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  delete internals.__TAURI_INTERNALS__;
});

describe('desktop shell with the real task-bound components', () => {
  it('ApprovalsView and ChangesView ask the backend about the newly selected task', async () => {
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => { root?.render(<StrictMode><App/></StrictMode>); });
    await flush();
    const pick = async (title: string) => {
      const item = [...container!.querySelectorAll<HTMLElement>('.task-sidebar .session-item')].find(b => b.textContent?.includes(title));
      await act(async () => { item!.click(); });
      await flush();
    };
    const ids = (command: string) => tauri.invoke.mock.calls.filter(c => c[0] === command).map(c => (c[1] as { taskId: string }).taskId);
    await pick('First');
    expect(ids('approvals_pending')).toContain('t1');
    expect(ids('changes_summary')).toContain('t1');
    await pick('Second');
    expect(ids('approvals_pending')).toContain('t2');
    expect(ids('changes_summary')).toContain('t2');
  });

  it('an unsent acceptance draft does not follow the user to another task', async () => {
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => { root?.render(<StrictMode><App/></StrictMode>); });
    await flush();
    const click = async (el: HTMLElement | undefined) => { expect(el).toBeTruthy(); await act(async () => { el!.click(); }); await flush(); };
    const pick = (title: string) => [...container!.querySelectorAll<HTMLElement>('.task-sidebar .session-item')].find(b => b.textContent?.includes(title));
    await click(pick('First'));
    await click([...container.querySelectorAll<HTMLElement>('[role="tab"]')].find(t => t.textContent === 'Acceptance'));
    const draft = () => container!.querySelector<HTMLTextAreaElement>('textarea')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(draft(), 'half-typed');
      draft().dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(draft().value).toBe('half-typed');
    await click(pick('Second'));
    expect(draft().value).toBe('');
  });
});
