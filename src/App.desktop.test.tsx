import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({
  invoke: vi.fn(),
  storeChanged: undefined as undefined | ((event: { payload: unknown }) => void),
  /** `store-changed` registers but never resolves, so the hook's first bump cannot mask a missing retry. */
  hang: false,
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: async (name: string, cb: (event: { payload: unknown }) => void) => {
    if (name === 'store-changed') {
      tauri.storeChanged = cb;
      if (tauri.hang) return new Promise<() => void>(() => undefined);
    }
    return () => undefined;
  },
}));
vi.mock('./components/ApprovalCard', () => ({
  ApprovalsView: ({ taskId }: { taskId?: string }) => <div data-testid="approvals" data-task={taskId}/>,
}));
vi.mock('./components/ChangesPanel', () => ({
  ChangesView: ({ taskId }: { taskId?: string }) => <div data-testid="changes" data-task={taskId}/>,
}));
vi.mock('./components/ChecksPanel', () => ({
  ChecksTab: ({ taskId, taskState }: { taskId?: string; taskState: string }) => <div data-testid="checks" data-task={taskId} data-state={taskState}/>,
  failedCount: () => 0,
  useChecksPolling: () => ({ checks: [], loaded: true }),
}));
vi.mock('./components/AcceptanceChecklist', () => ({
  AcceptanceChecklist: ({ taskId, canDefine, checklist, configuredChecks }: { taskId: string; canDefine: boolean; checklist?: { items: unknown[] }; configuredChecks?: unknown }) =>
    <div data-testid="acceptance" data-task={taskId} data-can-define={String(canDefine)} data-items={checklist?.items.length ?? 'none'} data-configured={String(configuredChecks)}/>,
}));
vi.mock('./components/AdapterSettings', () => ({ AdapterSettings: () => <div data-testid="adapters"/> }));

import { StrictMode, act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import App from './App';
import { demoProjects, demoSessions } from './demo';
import { DEFAULT_SETTINGS, saveLanguageSettings } from './i18n/language';
import { t } from './i18n/messages';
import { RETRY_MS, SELECTED_PROJECT_KEY } from './DesktopApp';
import { TASK_STATES } from './ipc/contract';
import type { ProjectView } from './ipc/projects';
import type { TaskView } from './ipc/tasks';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const internals = window as unknown as Record<string, unknown>;

const project = (id: string, name: string): ProjectView => ({ project_id: id, name, local_path: `C:\\src\\${name}`, policy_tier: 1, created_at: '2026-12-01T00:00:00Z' });
const task = (id: string, projectId: string, state: TaskView['state'], title = id): TaskView =>
  ({ task_id: id, project_id: projectId, title, state, interruption: null, acceptance: null, attention_reason: null });

let data: { projects: ProjectView[]; tasks: TaskView[] };
let root: Root | undefined;
let container: HTMLDivElement | undefined;

const flush = () => act(async () => { await new Promise(r => setTimeout(r, 0)); await new Promise(r => setTimeout(r, 0)); });

async function render(strict = false) {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => { root?.render(strict ? <StrictMode><App/></StrictMode> : <App/>); });
  await flush();
  return container;
}
const calls = (command: string) => tauri.invoke.mock.calls.filter(c => c[0] === command);
const q = (page: HTMLElement, selector: string) => page.querySelector<HTMLElement>(selector);
function button(page: HTMLElement, name: string) {
  return [...page.querySelectorAll<HTMLButtonElement>('button')].find(b => b.getAttribute('aria-label') === name || b.textContent?.trim() === name);
}
async function click(el: HTMLElement | null | undefined) {
  expect(el).toBeTruthy();
  await act(async () => { el!.click(); });
  await flush();
}
const sidebarTask = (page: HTMLElement, title: string) => [...page.querySelectorAll<HTMLElement>('.task-sidebar .session-item')].find(b => b.textContent?.includes(title));

beforeEach(() => {
  window.localStorage.clear();
  saveLanguageSettings({ ...DEFAULT_SETTINGS, global: { ...DEFAULT_SETTINGS.global, uiLocale: 'en-US' } });
  internals.__TAURI_INTERNALS__ = {};
  data = {
    projects: [project('p1', 'Alpha repo'), project('p2', 'Beta repo')],
    tasks: [task('t1', 'p1', 'running', 'Fix login'), task('t2', 'p1', 'verifying', 'Add tests'), task('t3', 'p2', 'queued', 'Beta task'),
      { ...task('t4', 'p1', 'interrupted', 'Crashed one'), interruption: { reason: 'process_crashed', phase: 'running' } }],
  };
  tauri.storeChanged = undefined;
  tauri.hang = false;
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    switch (command) {
      case 'startup_status': return { state: 'ready', recovered_items: 0 };
      case 'projects_list': return data.projects;
      case 'tasks_list': return data.tasks;
      case 'project_register': {
        const added = project('p3', 'Gamma repo');
        data.projects = [...data.projects, added];
        return { ...added, local_path: String(args?.path) };
      }
      case 'environment_report': throw { code: 'internal', message: 'not under test' };
      default: return undefined;
    }
  });
});

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  delete internals.__TAURI_INTERNALS__;
});

describe('desktop shell (Tauri mode)', () => {
  it('shows no demo data at all', async () => {
    const page = await render();
    await click(button(page, 'Session monitor, decisions needing attention: 0'));
    const text = page.textContent ?? '';
    for (const name of [...demoProjects.map(p => p.name), ...demoSessions.map(s => s.title), 'Refactor event types']) expect(text, name).not.toContain(name);
    expect(text).not.toContain('Review CI workflow');
    expect(q(page, '.preview-banner')).toBeNull();
    expect(q(page, '.mode-pill')).toBeNull();
    expect(q(page, '.timeline')).toBeNull();
    expect(text).toContain('Alpha repo');
    expect(text).toContain('Fix login');
  });

  it('has no session-search button and Ctrl+K opens no switcher', async () => {
    const page = await render();
    expect(button(page, 'Switch sessions (Ctrl/Cmd+K)')).toBeUndefined();
    act(() => window.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', ctrlKey: true, bubbles: true })));
    expect(page.querySelector('[role="dialog"]')).toBeNull();
  });

  it('binds the selected task to Approvals (once), Changes, Checks and Acceptance', async () => {
    const page = await render();
    expect(q(page, '[data-testid="approvals"]')).toBeNull();
    await click(sidebarTask(page, 'Fix login'));
    expect(page.querySelectorAll('[data-testid="approvals"]')).toHaveLength(1);
    expect(q(page, '[data-testid="approvals"]')!.dataset.task).toBe('t1');
    expect(q(page, '[data-testid="changes"]')!.dataset.task).toBe('t1');
    await click(button(page, 'Checks'));
    expect(q(page, '[data-testid="checks"]')!.dataset.task).toBe('t1');
    expect(q(page, '[data-testid="checks"]')!.dataset.state).toBe('running');
    await click(button(page, 'Acceptance'));
    expect(q(page, '[data-testid="acceptance"]')!.dataset.task).toBe('t1');
    await click(sidebarTask(page, 'Add tests'));
    expect(q(page, '[data-testid="approvals"]')!.dataset.task).toBe('t2');
    expect(q(page, '[data-testid="acceptance"]')!.dataset.task).toBe('t2');
  });

  it('feeds Acceptance from TaskView.acceptance and allows defining only before verification', async () => {
    const item = (id: string) => ({ item_id: id, description: id, verification: { kind: 'manual' }, status: 'failing' });
    const checklist = { version: 1, items: [item('i1'), item('i2')] };
    data.tasks[0] = { ...data.tasks[0]!, acceptance: checklist as unknown as TaskView['acceptance'] };
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    await click(button(page, 'Acceptance'));
    expect(q(page, '[data-testid="acceptance"]')!.dataset).toMatchObject({ canDefine: 'true', items: '2', configured: 'undefined' });
    await click(sidebarTask(page, 'Add tests'));
    expect(q(page, '[data-testid="acceptance"]')!.dataset).toMatchObject({ canDefine: 'false', items: 'none' });
  });

  it('switches between two projects and the task list follows', async () => {
    const page = await render();
    expect(sidebarTask(page, 'Fix login')).toBeDefined();
    expect(sidebarTask(page, 'Beta task')).toBeUndefined();
    await click(button(page, 'Beta repo'));
    expect(sidebarTask(page, 'Beta task')).toBeDefined();
    expect(sidebarTask(page, 'Fix login')).toBeUndefined();
    expect(window.localStorage.getItem(SELECTED_PROJECT_KEY)).toBe('p2');
  });

  it('restores the stored project, and falls back to the first one when it is gone', async () => {
    window.localStorage.setItem(SELECTED_PROJECT_KEY, 'p2');
    let page = await render();
    expect(sidebarTask(page, 'Beta task')).toBeDefined();
    act(() => root?.unmount());
    root = undefined;
    page.remove();
    window.localStorage.setItem(SELECTED_PROJECT_KEY, 'gone');
    page = await render();
    expect(sidebarTask(page, 'Fix login')).toBeDefined();
  });

  it('keeps the "+" button with projects present, and selects the project it registers', async () => {
    const page = await render();
    await click(button(page, 'Add project'));
    const dialog = q(page, '[role="dialog"]')!;
    expect(dialog.querySelector('form')).not.toBeNull();
    const input = dialog.querySelector<HTMLInputElement>('input[type="text"]')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'C:\\src\\gamma');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await click([...dialog.querySelectorAll<HTMLButtonElement>('button[type="submit"]')][0]);
    expect(calls('project_register')).toHaveLength(1);
    expect(q(page, '[role="dialog"]')).toBeNull();
    expect(button(page, 'Gamma repo')!.getAttribute('aria-current')).toBe('page');
    expect(window.localStorage.getItem(SELECTED_PROJECT_KEY)).toBe('p3');
  });

  it('"Manage projects" opens Settings on the Projects section with the project list', async () => {
    const page = await render();
    await click(button(page, 'Manage projects'));
    const settings = q(page, '[data-settings-view]')!;
    expect(settings.querySelector('#settings-section-title')!.textContent).toBe('Projects');
    expect(settings.querySelector('[data-testid="adapters"]')).toBeNull();
    expect(settings.textContent).toContain('Alpha repo');
    expect(settings.textContent).toContain('Beta repo');
  });

  it('the Settings button is enabled and opens Settings on its first section', async () => {
    const page = await render();
    const settingsButton = [...page.querySelectorAll<HTMLButtonElement>('.sidebar-bottom button')][0]!;
    expect(settingsButton.disabled).toBe(false);
    await click(settingsButton);
    expect(q(page, '[data-settings-view]')).not.toBeNull();
    expect(q(page, '[data-testid="adapters"]')).not.toBeNull();
  });

  it('keeps the environment, language and notification buttons; the bell has no count and no items', async () => {
    const page = await render();
    expect(button(page, 'Environment check')).toBeDefined();
    expect(button(page, 'Language settings')).toBeDefined();
    const bell = button(page, 'Session monitor, decisions needing attention: 0')!;
    expect(bell).toBeDefined();
    expect(q(page, '.bell-count')).toBeNull();
    await click(bell);
    const inbox = q(page, '[role="dialog"][aria-label="Session monitor"]')!;
    expect(inbox.querySelectorAll('.monitor-card')).toHaveLength(0);
    expect(inbox.textContent).not.toContain('Review CI workflow');
    await click(button(page, 'Toggle details'));
  });

  it('mounts TaskActions and InterruptedTaskNotice, and refetches after an action', async () => {
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    expect(q(page, '.interrupted-notice')).toBeNull();
    const before = calls('tasks_list').length;
    await click(button(page, 'Pause'));
    expect(calls('task_pause')).toEqual([['task_pause', { taskId: 't1' }]]);
    expect(calls('tasks_list').length).toBeGreaterThan(before);
    await click(sidebarTask(page, 'Crashed one'));
    expect(q(page, '.interrupted-notice')).not.toBeNull();
    expect(button(page, 'Resume task')).toBeDefined();
  });

  it('shows the state as text in the task header', async () => {
    const page = await render();
    await click(sidebarTask(page, 'Add tests'));
    expect(q(page, '.session-content h1')!.textContent).toBe('Add tests');
    expect(q(page, '.session-content .status')!.textContent).toBe('Task state: Checking');
  });

  it('refetches the lists when store-changed arrives', async () => {
    const page = await render();
    expect(sidebarTask(page, 'Late task')).toBeUndefined();
    data.tasks = [...data.tasks, task('t9', 'p1', 'queued', 'Late task')];
    expect(tauri.storeChanged).toBeDefined();
    await act(async () => { tauri.storeChanged!({ payload: { head_seq: 99 } }); });
    await flush();
    expect(sidebarTask(page, 'Late task')).toBeDefined();
  });

  it('with no project it shows the empty state and an "Add project" button', async () => {
    data = { projects: [], tasks: [] };
    const page = await render();
    expect(q(page, '.empty-main')!.textContent).toContain('Add a project to start');
    await click(q(page, '.empty-main button'));
    expect(q(page, '[role="dialog"] form')).not.toBeNull();
  });

  it('switching tasks leaves exactly one TaskActions, acting on the selected task, with no duplicate key', async () => {
    const errors = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    const page = await render();
    for (const title of ['Fix login', 'Add tests', 'Crashed one', 'Fix login']) await click(sidebarTask(page, title));
    expect(page.querySelectorAll('.task-actions')).toHaveLength(1);
    await click(button(page, 'Pause'));
    await click(button(page, 'Cancel task'));
    expect(calls('task_pause')).toEqual([['task_pause', { taskId: 't1' }]]);
    expect(calls('task_cancel')).toEqual([['task_cancel', { taskId: 't1' }]]);
    expect(errors.mock.calls.map(c => String(c[0]) + String(c[1] ?? ''))).not.toEqual(expect.arrayContaining([expect.stringMatching(/same key|duplicate key|unique "key"/i)]));
    expect(errors.mock.calls.filter(c => /key/i.test(String(c[0])))).toHaveLength(0);
    errors.mockRestore();
  });

  it('the notification panel is not worded as a preview and says there are no notifications', async () => {
    const page = await render();
    await click(button(page, 'Session monitor, decisions needing attention: 0'));
    const text = q(page, '[role="dialog"][aria-label="Session monitor"]')!.textContent ?? '';
    for (const key of ['monitor.explainer', 'monitor.empty', 'monitor.footer', 'monitor.subheading'] as const) expect(text, key).not.toContain(t('en-US', key));
    expect(text).not.toContain('SESSION SENTINEL');
    expect(text).toContain(t('en-US', 'monitor.liveEmpty'));
  });

  it('a failed task moves to Done once it is selected', async () => {
    data.tasks = [...data.tasks, task('t5', 'p1', 'failed', 'Broke')];
    const page = await render();
    const inGroup = (group: string) => [...page.querySelectorAll(`[data-task-group="${group}"] .session-item`)].some(b => b.textContent?.includes('Broke'));
    expect(inGroup('needs_you')).toBe(true);
    await click(sidebarTask(page, 'Broke'));
    expect(inGroup('done')).toBe(true);
    expect(inGroup('needs_you')).toBe(false);
  });

  it('retries a failing read once and then leaves it to the store-changed fallback', async () => {
    const base = tauri.invoke.getMockImplementation()!;
    tauri.invoke.mockImplementation(async (c: string, a?: Record<string, unknown>) => {
      if (c === 'tasks_list') throw { code: 'starting', message: 'starting' };
      return base(c, a);
    });
    const page = await render();
    expect(page.querySelector('[role="alert"]')).not.toBeNull();
    await act(async () => { await new Promise(r => setTimeout(r, RETRY_MS + 300)); });
    const afterRetry = calls('tasks_list').length;
    expect(afterRetry).toBeLessThanOrEqual(4);
    await act(async () => { await new Promise(r => setTimeout(r, RETRY_MS + 300)); });
    expect(calls('tasks_list').length).toBe(afterRetry);
  });

  it('applies a newer response over a slower older one, and an older one that arrives first', async () => {
    const base = tauri.invoke.getMockImplementation()!;
    const pending: Array<(tasks: TaskView[]) => void> = [];
    tauri.invoke.mockImplementation(async (c: string, a?: Record<string, unknown>) =>
      c === 'tasks_list' ? new Promise<TaskView[]>(resolve => pending.push(resolve)) : base(c, a));
    const page = await render();
    pending.splice(0).forEach(resolve => resolve(data.tasks));
    await flush();
    const fire = async (head: number) => { await act(async () => { tauri.storeChanged!({ payload: { head_seq: head } }); }); await flush(); };
    await fire(1);
    await fire(2);
    expect(pending).toHaveLength(2);
    pending[0]!([...data.tasks, task('s1', 'p1', 'queued', 'Stale A')]);
    await flush();
    expect(sidebarTask(page, 'Stale A')).toBeDefined();
    pending[1]!([...data.tasks, task('s2', 'p1', 'queued', 'Fresh B')]);
    await flush();
    expect(sidebarTask(page, 'Fresh B')).toBeDefined();
    expect(sidebarTask(page, 'Stale A')).toBeUndefined();
    await fire(3);
    await fire(4);
    pending[3]!([...data.tasks, task('s4', 'p1', 'queued', 'Fresh D')]);
    await flush();
    pending[2]!([...data.tasks, task('s3', 'p1', 'queued', 'Stale C')]);
    await flush();
    expect(sidebarTask(page, 'Fresh D')).toBeDefined();
    expect(sidebarTask(page, 'Stale C')).toBeUndefined();
  });

  it('Escape in the Add project dialog opened from Settings closes only the dialog', async () => {
    const page = await render();
    await click(button(page, 'Manage projects'));
    const settings = q(page, '[data-settings-view]')!;
    await click([...settings.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent === 'Add project'));
    const dialog = q(page, '[role="dialog"][aria-labelledby="add-project-title"]')!;
    await act(async () => { dialog.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    expect(q(page, '[role="dialog"][aria-labelledby="add-project-title"]')).toBeNull();
    expect(q(page, '[data-settings-view]')).not.toBeNull();
  });

  it('loads the lists under React.StrictMode (effects run twice in development)', async () => {
    const page = await render(true);
    expect(sidebarTask(page, 'Fix login')).toBeDefined();
    expect(page.textContent).not.toContain('Reading projects and tasks');
  });

  it('retries a read that failed at startup, within RETRY_MS, and then loads', async () => {
    tauri.hang = true;
    const base = tauri.invoke.getMockImplementation()!;
    let attempts = 0;
    tauri.invoke.mockImplementation(async (c: string, a?: Record<string, unknown>) => {
      if (c === 'tasks_list' && attempts++ === 0) throw { code: 'starting', message: 'starting' };
      return base(c, a);
    });
    const page = await render();
    expect(sidebarTask(page, 'Fix login')).toBeUndefined();
    expect(calls('tasks_list')).toHaveLength(1);
    await act(async () => { await new Promise(r => setTimeout(r, RETRY_MS + 300)); });
    expect(calls('tasks_list')).toHaveLength(2);
    expect(sidebarTask(page, 'Fix login')).toBeDefined();
  });

  it('after a success the next failure is retried again (fail, succeed, fail, retry)', async () => {
    tauri.hang = true;
    const base = tauri.invoke.getMockImplementation()!;
    let attempts = 0;
    tauri.invoke.mockImplementation(async (c: string, a?: Record<string, unknown>) => {
      if (c === 'tasks_list') {
        const n = ++attempts;
        if (n === 1 || n === 3) throw { code: 'starting', message: 'starting' };
      }
      return base(c, a);
    });
    const page = await render();
    await act(async () => { await new Promise(r => setTimeout(r, RETRY_MS + 300)); });
    expect(sidebarTask(page, 'Fix login')).toBeDefined();
    data.tasks = [...data.tasks, task('t9', 'p1', 'queued', 'Late task')];
    await act(async () => { tauri.storeChanged!({ payload: { head_seq: 5 } }); });
    await flush();
    expect(sidebarTask(page, 'Late task')).toBeUndefined();
    await act(async () => { await new Promise(r => setTimeout(r, RETRY_MS + 300)); });
    expect(attempts).toBe(4);
    expect(sidebarTask(page, 'Late task')).toBeDefined();
  });

  it('review_task_core_preview: a task in review has TaskActions and exactly the Changes, Checks and Acceptance tabs', async () => {
    data.tasks = [...data.tasks, task('t6', 'p1', 'review', 'Reviewing')];
    const page = await render();
    await click(sidebarTask(page, 'Reviewing'));
    expect(q(page, '.task-actions')).not.toBeNull();
    expect([...page.querySelectorAll('[role="tab"]')].map(t => t.textContent)).toEqual(['Changes', 'Checks', 'Acceptance']);
  });

  it('canDefine is true only in queued, preparing and running', async () => {
    data.tasks = TASK_STATES.map(state => ({
      ...task(`s-${state}`, 'p1', state, `[${state}]`),
      interruption: state === 'interrupted' ? { reason: 'process_crashed' as const, phase: 'running' as const } : null,
    }));
    const page = await render();
    await click(sidebarTask(page, `[${TASK_STATES[0]}]`));
    await click(button(page, 'Acceptance'));
    for (const state of TASK_STATES) {
      await click(sidebarTask(page, `[${state}]`));
      expect(q(page, '[data-testid="acceptance"]')!.dataset.canDefine, state).toBe(['queued', 'preparing', 'running'].includes(state) ? 'true' : 'false');
    }
  });

  it('a failed action on one task does not leave its error on the next task', async () => {
    const base = tauri.invoke.getMockImplementation()!;
    tauri.invoke.mockImplementation(async (c: string, a?: Record<string, unknown>) => {
      if (c === 'task_pause') throw { code: 'internal', message: 'boom' };
      return base(c, a);
    });
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    await click(button(page, 'Pause'));
    expect(q(page, '.task-actions [role="alert"]')).not.toBeNull();
    await click(sidebarTask(page, 'Add tests'));
    expect(q(page, '.task-actions')).not.toBeNull();
    expect(q(page, '.task-actions [role="alert"]')).toBeNull();
  });

  it('after switching project, no TaskActions, notice or Inspector tab is left for a task that is not shown', async () => {
    const page = await render();
    await click(sidebarTask(page, 'Crashed one'));
    expect(q(page, '.interrupted-notice')).not.toBeNull();
    await click(sidebarTask(page, 'Fix login'));
    expect(q(page, '.task-actions')).not.toBeNull();
    expect(page.querySelectorAll('[role="tab"]').length).toBeGreaterThan(0);
    await click(button(page, 'Beta repo'));
    expect(q(page, '.task-actions')).toBeNull();
    expect(q(page, '.interrupted-notice')).toBeNull();
    expect(page.querySelectorAll('[role="tab"]')).toHaveLength(0);
    expect(q(page, '[data-testid="approvals"]')).toBeNull();
  });

  it('a pause on task A that rejects after switching to task B shows no alert on B and does not unlock B', async () => {
    let reject!: (reason: unknown) => void;
    const pending = new Promise<void>((_, r) => { reject = r; });
    const base = tauri.invoke.getMockImplementation()!;
    tauri.invoke.mockImplementation(async (c: string, a?: Record<string, unknown>) => {
      if (c === 'task_pause' && a?.taskId === 't1') return pending;
      return base(c, a);
    });
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    await click(button(page, 'Pause'));
    expect(calls('task_pause')).toEqual([['task_pause', { taskId: 't1' }]]);
    await click(sidebarTask(page, 'Add tests'));
    const pauseB = button(page, 'Pause') as HTMLButtonElement;
    expect(pauseB.disabled).toBe(false);
    await act(async () => { reject({ code: 'internal', message: 'late boom' }); });
    await flush();
    expect(q(page, '.task-actions [role="alert"]')).toBeNull();
    expect((button(page, 'Pause') as HTMLButtonElement).disabled).toBe(false);
    await click(button(page, 'Pause'));
    expect(calls('task_pause')).toEqual([['task_pause', { taskId: 't1' }], ['task_pause', { taskId: 't2' }]]);
  });
});
